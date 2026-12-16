use super::*;
use crate::{HostTransport, KeyAction, PhysicalKey, PtySize, Session, SessionOptions};
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct InputLog {
    bytes: Vec<u8>,
    cancel_on_write: Option<Cancel>,
}

struct Host(Arc<Mutex<InputLog>>);

impl Write for Host {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut log = self.0.lock().unwrap();
        log.bytes.extend_from_slice(bytes);
        if let Some(cancel) = log.cancel_on_write.take() {
            cancel.cancel();
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl HostTransport for Host {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}

fn attached(scheduler: &mut Scheduler) -> (SessionId, Arc<Mutex<InputLog>>) {
    let log = Arc::new(Mutex::new(InputLog::default()));
    let session = Session::attach(SessionOptions::default(), Host(log.clone())).unwrap();
    (scheduler.insert(session).unwrap(), log)
}

fn feed(scheduler: &mut Scheduler, id: SessionId, bytes: &[u8]) {
    scheduler
        .with_session(id, |session| session.feed(bytes))
        .unwrap()
        .1
        .unwrap();
}

fn budget(actions: usize, bytes: usize) -> SequenceBudget {
    SequenceBudget {
        actions: NonZeroUsize::new(actions).unwrap(),
        bytes: NonZeroUsize::new(bytes).unwrap(),
    }
}

fn key(text: &str) -> KeyInput {
    KeyInput {
        action: KeyAction::Press,
        physical_key: PhysicalKey::Unidentified,
        modifiers: 0,
        consumed_modifiers: 0,
        unshifted_codepoint: None,
        text: text.into(),
        composing: false,
    }
}

fn mouse() -> MouseInput {
    MouseInput {
        action: "press".into(),
        button: "left".into(),
        column: 1,
        row: 2,
        column_fraction: 0.5,
        row_fraction: 0.5,
        modifiers: 0,
    }
}

#[test]
fn byte_and_action_budgets_yield_without_losing_or_repeating_input() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .with_budget(budget(2, 3))
        .send(b"abcd".to_vec())
        .send(b"ef".to_vec())
        .send(b"gh".to_vec());
    let now = sequence.wait.started;
    assert!(matches!(sequence.poll_with_clock(&mut scheduler, || now),
        Ok(Poll::Pending { deadline }) if deadline == now));
    assert_eq!(log.lock().unwrap().bytes, b"abc");
    feed(&mut scheduler, id, b"output between chunks");
    assert!(matches!(sequence.poll_with_clock(&mut scheduler, || now),
        Ok(Poll::Pending { deadline }) if deadline == now));
    assert_eq!(log.lock().unwrap().bytes, b"abcdef");
    let Poll::Matched(observation) = sequence.poll_with_clock(&mut scheduler, || now).unwrap()
    else {
        panic!("sequence did not complete");
    };
    assert_eq!(log.lock().unwrap().bytes, b"abcdefgh");
    assert!(observation.visible_text.contains("output between chunks"));

    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .with_budget(budget(2, 100))
        .delay(Duration::ZERO)
        .send(b"1".to_vec())
        .send(b"2".to_vec());
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Pending { .. })
    ));
    assert_eq!(log.lock().unwrap().bytes, b"abcdefgh1");
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Matched(_))
    ));
    assert_eq!(log.lock().unwrap().bytes, b"abcdefgh12");
}

#[test]
fn pacing_and_delays_use_one_deadline_and_leave_output_service_to_owner() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let interval = Duration::from_millis(5);
    let delay = Duration::from_millis(7);
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .send_paced(b"ab".to_vec(), interval)
        .delay(delay)
        .send(b"c".to_vec());
    let start = sequence.wait.started;
    let total = sequence.deadline();
    assert!(matches!(sequence.poll_with_clock(&mut scheduler, || start),
        Ok(Poll::Pending { deadline }) if deadline == start + interval));
    assert_eq!(log.lock().unwrap().bytes, b"a");
    let before = start + interval - Duration::from_nanos(1);
    assert!(
        matches!(sequence.poll_with_clock(&mut scheduler, || before),
        Ok(Poll::Pending { deadline }) if deadline == start + interval)
    );
    assert_eq!(log.lock().unwrap().bytes, b"a");
    let second = start + interval;
    assert!(
        matches!(sequence.poll_with_clock(&mut scheduler, || second),
        Ok(Poll::Pending { deadline }) if deadline == second + delay)
    );
    assert_eq!(log.lock().unwrap().bytes, b"ab");
    feed(&mut scheduler, id, b"output during delay");
    let Poll::Matched(observation) = sequence
        .poll_with_clock(&mut scheduler, || second + delay)
        .unwrap()
    else {
        panic!("delay did not complete");
    };
    assert_eq!(log.lock().unwrap().bytes, b"abc");
    assert!(observation.visible_text.contains("output during delay"));
    assert_eq!(sequence.deadline(), total);
}

#[test]
fn cancellation_and_timeout_between_actions_prevent_later_input() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let mut cancelled = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .send(b"a".to_vec())
        .send(b"never".to_vec());
    log.lock().unwrap().cancel_on_write = Some(cancelled.cancellation_handle());
    assert!(matches!(
        cancelled.poll(&mut scheduler),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        cancelled.poll(&mut scheduler),
        Err(Error::Cancelled)
    ));
    assert_eq!(log.lock().unwrap().bytes, b"a");

    let mut expired = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .send(b"b".to_vec())
        .send(b"never".to_vec());
    let start = expired.wait.started;
    let deadline = expired.deadline();
    let mut first = true;
    let result = expired.poll_with_clock(&mut scheduler, || {
        if std::mem::take(&mut first) {
            start
        } else {
            deadline
        }
    });
    assert!(matches!(result, Err(Error::TimedOut)));
    assert!(matches!(expired.poll(&mut scheduler), Err(Error::TimedOut)));
    assert_eq!(log.lock().unwrap().bytes, b"ab");
}

#[test]
fn final_paced_chunk_establishes_freshness_after_interleaved_output() {
    let mut scheduler = Scheduler::default();
    let (id, _) = attached(&mut scheduler);
    feed(&mut scheduler, id, b"ready");
    let interval = Duration::from_millis(5);
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .send_paced(b"ab".to_vec(), interval)
        .delay(Duration::ZERO)
        .expect(Condition::VisibleText("ready".into()));
    let start = sequence.wait.started;
    assert!(matches!(
        sequence.poll_with_clock(&mut scheduler, || start),
        Ok(Poll::Pending { .. })
    ));
    feed(&mut scheduler, id, b"\r\nready");
    assert!(matches!(
        sequence.poll_with_clock(&mut scheduler, || start + interval),
        Ok(Poll::Pending { .. })
    ));
    feed(&mut scheduler, id, b"\r\nlog");
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Pending { .. })
    ));
    feed(&mut scheduler, id, b"\r\nready");
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Matched(_))
    ));
}

#[test]
fn keyboard_and_mouse_use_live_modes_and_atomic_byte_budgets() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let delay = Duration::from_millis(5);
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .delay(delay)
        .keyboard(key("k"))
        .mouse(mouse());
    let start = sequence.wait.started;
    assert!(matches!(
        sequence.poll_with_clock(&mut scheduler, || start),
        Ok(Poll::Pending { .. })
    ));
    feed(&mut scheduler, id, b"\x1b[?1000h\x1b[?1006h");
    assert!(matches!(
        sequence.poll_with_clock(&mut scheduler, || start + delay),
        Ok(Poll::Pending { .. })
    ));
    assert_eq!(log.lock().unwrap().bytes, b"k");
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Matched(_))
    ));
    assert_eq!(log.lock().unwrap().bytes, b"k\x1b[<0;2;3M");

    let baseline = log.lock().unwrap().bytes.clone();
    for input in [
        Input::Keyboard(Some(key("oversized"))),
        Input::Mouse(Some(mouse())),
    ] {
        let mut rejected = Sequence::new(&scheduler, id, Duration::from_secs(1))
            .unwrap()
            .with_budget(budget(2, 1))
            .input(input)
            .send(b"never".to_vec());
        assert!(matches!(
            rejected.poll(&mut scheduler),
            Err(Error::InputExceedsBudget { limit: 1 })
        ));
        assert!(matches!(
            rejected.poll(&mut scheduler),
            Err(Error::InputExceedsBudget { limit: 1 })
        ));
        assert_eq!(log.lock().unwrap().bytes, baseline);
    }
}

#[test]
fn cancelled_delay_and_pacing_timeout_do_not_submit_remaining_bytes() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let mut delayed = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .delay(Duration::from_secs(10))
        .send(b"never".to_vec());
    assert!(matches!(delayed.poll(&mut scheduler),
        Ok(Poll::Pending { deadline }) if deadline == delayed.deadline()));
    delayed.cancellation_handle().cancel();
    assert!(matches!(
        delayed.poll(&mut scheduler),
        Err(Error::Cancelled)
    ));
    assert!(log.lock().unwrap().bytes.is_empty());

    let mut paced = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .send_paced(b"ab".to_vec(), Duration::from_secs(10));
    assert!(matches!(paced.poll(&mut scheduler),
        Ok(Poll::Pending { deadline }) if deadline == paced.deadline()));
    let deadline = paced.deadline();
    assert!(matches!(
        paced.poll_with_clock(&mut scheduler, || deadline),
        Err(Error::TimedOut)
    ));
    assert_eq!(log.lock().unwrap().bytes, b"a");
}

#[test]
fn revision_guard_waits_for_first_input_and_does_not_recheck_paced_bytes() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let guard = RevisionGuard::capture(scheduler.session(id).unwrap());
    let delay = Duration::from_millis(5);
    let mut stale = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .with_guard(guard)
        .delay(delay)
        .send(b"never".to_vec());
    let start = stale.wait.started;
    assert!(matches!(
        stale.poll_with_clock(&mut scheduler, || start),
        Ok(Poll::Pending { .. })
    ));
    feed(&mut scheduler, id, b"changed before first input");
    assert!(matches!(
        stale.poll_with_clock(&mut scheduler, || start + delay),
        Err(Error::StaleRevision { .. })
    ));
    assert!(log.lock().unwrap().bytes.is_empty());
    assert!(matches!(
        stale.poll(&mut scheduler),
        Err(Error::StaleRevision { .. })
    ));

    let guard = RevisionGuard::capture(scheduler.session(id).unwrap());
    let mut paced = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .with_guard(guard)
        .send_paced(b"ab".to_vec(), delay);
    let start = paced.wait.started;
    assert!(matches!(
        paced.poll_with_clock(&mut scheduler, || start),
        Ok(Poll::Pending { .. })
    ));
    assert_eq!(log.lock().unwrap().bytes, b"a");
    feed(&mut scheduler, id, b"changed after first input");
    assert!(matches!(
        paced.poll_with_clock(&mut scheduler, || start + delay),
        Ok(Poll::Matched(_))
    ));
    assert_eq!(log.lock().unwrap().bytes, b"ab");
    assert!(paced.input_receipts().is_empty());
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn encoded_input_keeps_receipts_when_capture_fails_after_admission() {
    for mouse_input in [false, true] {
        let mut command = std::process::Command::new("/bin/sh");
        command.args([
            "-c",
            if mouse_input {
                "printf '\\033[?1006h\\033[?1000h'; while read -r line; do :; done"
            } else {
                "while read -r line; do :; done"
            },
        ]);
        let mut session = Session::spawn_command(SessionOptions::default(), command).unwrap();
        session
            .start_stream(
                crate::stream::Options {
                    input: true,
                    ..Default::default()
                },
                |event: crate::stream::Event<'_>| {
                    if matches!(event.data, crate::stream::Data::Input(..)) {
                        return Err(io::Error::other("capture failed"));
                    }
                    Ok(())
                },
            )
            .unwrap();
        let mut scheduler = Scheduler::default();
        let id = scheduler.insert(session).unwrap();
        if mouse_input {
            Wait::new(
                &scheduler,
                id,
                Condition::Mode {
                    mode: crate::automation::TerminalMode::MouseTracking,
                    enabled: true,
                },
                Duration::from_secs(2),
            )
            .unwrap()
            .run(&mut scheduler, |_, _| Ok(()))
            .unwrap();
        }
        let sequence = Sequence::new(&scheduler, id, Duration::from_secs(1)).unwrap();
        let mut sequence = if mouse_input {
            sequence.mouse(mouse())
        } else {
            sequence.keyboard(key("x"))
        };
        assert!(matches!(
            sequence.poll(&mut scheduler),
            Err(Error::Session(_))
        ));
        assert_eq!(sequence.input_receipts().len(), 1);
        let receipt = sequence.input_receipts()[0];
        assert!(receipt.end > receipt.start);
        let admitted = scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes;
        assert_eq!(receipt.end, admitted);
        assert!(matches!(
            sequence.poll(&mut scheduler),
            Err(Error::Session(_))
        ));
        assert_eq!(sequence.input_receipts(), &[receipt]);
        assert_eq!(
            scheduler
                .session(id)
                .unwrap()
                .transport_diagnostics()
                .unwrap()
                .accepted_input_bytes,
            admitted
        );
    }
}
