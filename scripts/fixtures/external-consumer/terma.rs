mod common;

use common::{Result, TIMEOUT};
use serde::de::DeserializeOwned;
use std::{
    cell::RefCell,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    rc::Rc,
    time::Instant,
};
use terminal_engine::{
    HostTransport, InputDelivery, InputDeliveryState, KeyAction, KeyInput, PhysicalKey, PtySize,
    Scheduler, Session, SessionOptions,
    automation::{Condition, RevisionGuard},
};
use terminal_engine_operations::{
    Operation, OperationPoll, Permissions, TerminalOperations,
    contract::{self, Action, Interaction, Sent, Snapshot, TerminalRequest},
};

fn complete<T: DeserializeOwned>(scheduler: &mut Scheduler, operation: Operation) -> Result<T> {
    let value = match operation {
        Operation::Complete(value) => value,
        Operation::Pending(mut pending) => loop {
            let updates = scheduler.service();
            match pending.poll_updates(scheduler, &updates)? {
                OperationPoll::Complete(value) => break value,
                OperationPoll::Pending { deadline } => {
                    scheduler.wait(Some(deadline.saturating_duration_since(Instant::now())));
                }
            }
        },
    };
    Ok(serde_json::from_value(value)?)
}

fn call<T: DeserializeOwned>(
    terminal: &mut TerminalOperations,
    scheduler: &mut Scheduler,
    request: TerminalRequest,
) -> Result<T> {
    let operation = terminal.dispatch(scheduler, request)?;
    complete(scheduler, operation)
}

fn wait(condition: Condition) -> TerminalRequest {
    TerminalRequest::Wait {
        request: contract::Wait {
            session_id: "latest".into(),
            condition,
            timeout_ms: TIMEOUT.as_millis() as u64,
        },
    }
}

fn owned(terminal: &mut TerminalOperations, scheduler: &mut Scheduler) -> Result {
    let spawned: Snapshot = call(
        terminal,
        scheduler,
        TerminalRequest::Spawn {
            request: contract::Spawn {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), common::CHILD.into()],
                cwd: None,
                columns: 40,
                rows: 8,
            },
        },
    )?;
    let id = spawned.session.id;
    let ready: Snapshot = call(
        terminal,
        scheduler,
        wait(Condition::All(vec![
            Condition::Geometry {
                columns: 40,
                rows: 8,
            },
            Condition::VisibleText("fixture-ready".into()),
        ])),
    )?;
    let first: Interaction = call(
        terminal,
        scheduler,
        TerminalRequest::Interact {
            request: contract::Interact {
                session_id: id.to_string(),
                guard: Some(ready.revisions),
                timeout_ms: TIMEOUT.as_millis() as u64,
                actions: vec![
                    Action::Keyboard {
                        input: KeyInput {
                            action: KeyAction::Press,
                            physical_key: PhysicalKey::C,
                            modifiers: 0,
                            consumed_modifiers: 0,
                            unshifted_codepoint: Some('c'),
                            text: "consumer keyboard".into(),
                            composing: false,
                        },
                    },
                    Action::Keyboard {
                        input: common::enter(),
                    },
                    Action::Expect {
                        condition: Condition::VisibleText("keyboard:consumer keyboard".into()),
                    },
                ],
            },
        },
    )?;
    assert!(first.failure.is_none(), "{:?}", first.failure);
    assert!(!first.receipts.is_empty());
    assert!(
        first
            .snapshot
            .unwrap()
            .visible_text
            .contains("keyboard:consumer keyboard")
    );

    // Cancel only after one real admission. Cancellation must retain that receipt.
    let Operation::Pending(mut pending) = terminal.dispatch(
        scheduler,
        TerminalRequest::Interact {
            request: contract::Interact {
                session_id: id.to_string(),
                guard: None,
                timeout_ms: TIMEOUT.as_millis() as u64,
                actions: vec![
                    Action::Send {
                        text: "consumer raw".into(),
                        pace_ms: 0,
                    },
                    Action::Expect {
                        condition: Condition::VisibleText("never emitted".into()),
                    },
                ],
            },
        },
    )?
    else {
        return Err("interaction did not yield to its host".into());
    };
    let updates = scheduler.service();
    assert!(matches!(
        pending.poll_updates(scheduler, &updates)?,
        OperationPoll::Pending { .. }
    ));
    pending.cancellation_handle().cancel();
    let cancelled: Interaction = complete(scheduler, Operation::Pending(pending))?;
    assert_eq!(cancelled.failure.unwrap().code, "cancelled");
    assert_eq!(cancelled.receipts.len(), 1);
    let raw_receipt = cancelled.receipts[0];
    assert_eq!(
        raw_receipt.end - raw_receipt.start,
        b"consumer raw".len() as u64
    );

    let resized: Snapshot = call(
        terminal,
        scheduler,
        TerminalRequest::Resize {
            request: contract::Resize {
                session_id: id.to_string(),
                columns: 52,
                rows: 10,
            },
        },
    )?;
    assert_eq!((resized.session.columns, resized.session.rows), (52, 10));
    // This is a new Enter action, not a retry of the cancelled operation's input.
    let sent: Sent = call(
        terminal,
        scheduler,
        TerminalRequest::Send {
            request: contract::Send {
                session_id: id.to_string(),
                text: "\r".into(),
                guard: Some(resized.revisions),
            },
        },
    )?;
    assert!(sent.failure.is_none());
    let enter_receipt = sent.receipt.ok_or("owned send omitted admission receipt")?;
    let final_state: Snapshot = call(terminal, scheduler, wait(Condition::Exited))?;
    assert!(!final_state.session.alive && final_state.output_drained);
    assert_eq!(final_state.session.exit_code, Some(7));
    for text in [
        "keyboard:consumer keyboard",
        "raw:consumer raw",
        "size:10 52",
        "final-drain-marker",
    ] {
        assert!(
            final_state.visible_text.contains(text),
            "missing final output: {text}"
        );
    }
    for receipt in first
        .receipts
        .into_iter()
        .chain([raw_receipt, enter_receipt])
    {
        let delivery: InputDelivery = call(
            terminal,
            scheduler,
            TerminalRequest::Delivery {
                request: contract::Delivery { receipt },
            },
        )?;
        assert_eq!(delivery.state, InputDeliveryState::Delivered);
        assert_eq!(delivery.accepted_bytes, delivery.delivered_bytes);
    }
    let _: contract::Terminated = call(
        terminal,
        scheduler,
        TerminalRequest::Terminate {
            request: contract::Terminate {
                session_id: id.to_string(),
            },
        },
    )?;
    assert!(scheduler.session(id).is_none());
    Ok(())
}

struct AttachedHost {
    input: UnixStream,
    sizes: Rc<RefCell<Vec<PtySize>>>,
}
impl Write for AttachedHost {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.input.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.input.flush()
    }
}
impl HostTransport for AttachedHost {
    fn resize(&mut self, size: PtySize) -> io::Result<()> {
        self.sizes.borrow_mut().push(size);
        Ok(())
    }
}

fn attached(terminal: &mut TerminalOperations, scheduler: &mut Scheduler) -> Result {
    let (input, mut peer) = UnixStream::pair()?;
    peer.set_nonblocking(true)?;
    let sizes = Rc::new(RefCell::new(Vec::new()));
    let session = Session::attach(
        SessionOptions::default(),
        AttachedHost {
            input,
            sizes: sizes.clone(),
        },
    )?;
    let id = scheduler.insert(session)?;
    terminal.set_latest(scheduler, id)?;
    scheduler
        .with_session(id, |session| session.feed(b"attached-ready\r\n"))
        .unwrap()
        .1?;
    let observed: Snapshot = call(
        terminal,
        scheduler,
        TerminalRequest::Observe {
            request: contract::Observe {
                session_id: "latest".into(),
            },
        },
    )?;
    let guard = observed.revisions;
    let operation = terminal.dispatch(
        scheduler,
        TerminalRequest::Interact {
            request: contract::Interact {
                session_id: "latest".into(),
                guard: Some(guard),
                timeout_ms: TIMEOUT.as_millis() as u64,
                actions: vec![Action::Send {
                    text: "must-not-send".into(),
                    pace_ms: 0,
                }],
            },
        },
    )?;
    // A host mutation between queue acceptance and execution must invalidate input.
    scheduler
        .with_session(id, |session| session.feed(b"changed before execution\r\n"))
        .unwrap()
        .1?;
    let rejected: Interaction = complete(scheduler, operation)?;
    assert!(rejected.receipts.is_empty());
    assert_eq!(rejected.failure.unwrap().code, "stale_revision");
    let mut bytes = [0; 32];
    assert_eq!(
        peer.read(&mut bytes).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let stale = terminal.dispatch(
        scheduler,
        TerminalRequest::Send {
            request: contract::Send {
                session_id: "latest".into(),
                text: "must-not-send".into(),
                guard: Some(guard),
            },
        },
    );
    assert_eq!(
        stale.err().ok_or("stale send was admitted")?.code,
        "stale_revision"
    );

    let current_guard = RevisionGuard::capture(scheduler.session(id).unwrap());
    let sent: Sent = call(
        terminal,
        scheduler,
        TerminalRequest::Send {
            request: contract::Send {
                session_id: "latest".into(),
                text: "host-input".into(),
                guard: Some(current_guard),
            },
        },
    )?;
    assert!(sent.receipt.is_none() && sent.delivery.is_none() && sent.failure.is_none());
    peer.read_exact(&mut bytes[..b"host-input".len()])?;
    assert_eq!(&bytes[..b"host-input".len()], b"host-input");
    let _: Snapshot = call(
        terminal,
        scheduler,
        TerminalRequest::Resize {
            request: contract::Resize {
                session_id: "latest".into(),
                columns: 52,
                rows: 10,
            },
        },
    )?;
    assert_eq!(sizes.borrow().last().unwrap().columns, 52);
    assert_eq!(sizes.borrow().last().unwrap().rows, 10);
    scheduler
        .with_session(id, |session| {
            session.feed(b"attached-final\r\n")?;
            session.finish_attached(3)
        })
        .unwrap()
        .1?;
    let final_state: Snapshot = call(
        terminal,
        scheduler,
        wait(Condition::All(vec![
            Condition::Exited,
            Condition::Geometry {
                columns: 52,
                rows: 10,
            },
            Condition::VisibleText("attached-final".into()),
        ])),
    )?;
    assert!(final_state.output_drained && !final_state.session.alive);
    assert_eq!(final_state.session.exit_code, Some(3));
    Ok(())
}

fn main() -> Result {
    let mut scheduler = Scheduler::default();
    let mut terminal = TerminalOperations::new(Permissions::all());
    owned(&mut terminal, &mut scheduler)?;
    attached(&mut terminal, &mut scheduler)?;
    println!(
        "Terma consumer passed: embedded host, typed conditions, guarded execution, receipts, cancellation, owned PTY and attachment"
    );
    Ok(())
}
