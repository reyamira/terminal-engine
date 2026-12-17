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
    fail_write: bool,
}

struct Host(Arc<Mutex<InputLog>>);

impl Write for Host {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut log = self.0.lock().unwrap();
        if log.fail_write {
            return Err(io::Error::other("write failed"));
        }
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
fn external_owner_runs_expect_send_expect_without_duplicate_sends() {
    let mut scheduler = Scheduler::default();
    let (id, sent) = attached(&mut scheduler);
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .expect(Condition::VisibleText("ready".into()))
        .send(b"first\r".to_vec())
        .expect(Condition::VisibleText("ready".into()))
        .send(b"second\r".to_vec())
        .expect(Condition::VisibleText("done".into()));
    let deadline = sequence.deadline();
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Pending { .. })
    ));
    assert!(sent.lock().unwrap().bytes.is_empty());
    feed(&mut scheduler, id, b"ready");
    let updates = scheduler.service();
    assert!(matches!(
        sequence.poll_updates(&mut scheduler, &updates),
        Ok(Poll::Pending { .. })
    ));
    assert_eq!(sent.lock().unwrap().bytes, b"first\r");
    feed(&mut scheduler, id, b"\r\nlog");
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Pending { .. })
    ));
    assert_eq!(sent.lock().unwrap().bytes, b"first\r");
    feed(&mut scheduler, id, b"\r\nready");
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Pending { .. })
    ));
    assert_eq!(sent.lock().unwrap().bytes, b"first\rsecond\r");
    feed(&mut scheduler, id, b"\r\ndone");
    let Poll::Matched(observation) = sequence.poll(&mut scheduler).unwrap() else {
        panic!("sequence did not complete");
    };
    assert!(observation.visible_text.contains("done"));
    assert_eq!(sequence.deadline(), deadline);
}

#[test]
fn failed_send_stops_later_side_effects() {
    let mut scheduler = Scheduler::default();
    let (failed, log) = attached(&mut scheduler);
    log.lock().unwrap().fail_write = true;
    let mut sequence = Sequence::new(&scheduler, failed, Duration::from_secs(1))
        .unwrap()
        .send(b"fail".to_vec())
        .send(b"later".to_vec());
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Err(Error::Session(_))
    ));
    scheduler.remove(failed);
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Err(Error::Session(_))
    ));
}

#[test]
fn external_service_errors_prevent_sends() {
    let mut scheduler = Scheduler::default();
    let (id, sent) = attached(&mut scheduler);
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .send(b"never".to_vec());
    let updates = [SessionUpdate {
        id,
        revision: 0,
        changed: false,
        bytes_consumed: 0,
        alive: true,
        output_drained: true,
        error: Some("parser failed".into()),
    }];
    assert!(
        matches!(sequence.poll_updates(&mut scheduler, &updates), Err(Error::Session(error)) if error.to_string() == "parser failed")
    );
    assert!(sent.lock().unwrap().bytes.is_empty());
}

#[test]
fn blocking_driver_handles_host_responses_and_cancel_wakes() {
    let mut scheduler = Scheduler::default();
    let (id, sent) = attached(&mut scheduler);
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .expect(Condition::VisibleText("ready".into()))
        .send(b"answer\r".to_vec())
        .expect(Condition::VisibleText("reply".into()));
    let wake = scheduler.wake_handle();
    let (publish, receive) = std::sync::mpsc::channel();
    let (input_ready, wait_input) = std::sync::mpsc::channel();
    let producer = std::thread::spawn(move || {
        publish.send(b"ready".as_slice()).unwrap();
        wake.wake();
        wait_input.recv().unwrap();
        publish.send(b"\r\nreply".as_slice()).unwrap();
        wake.wake();
    });
    let mut signal = Some(input_ready);
    sequence
        .run(&mut scheduler, |scheduler, _| {
            for bytes in receive.try_iter() {
                scheduler
                    .with_session(id, |session| session.feed(bytes))
                    .unwrap()
                    .1?;
            }
            if !sent.lock().unwrap().bytes.is_empty()
                && let Some(signal) = signal.take()
            {
                signal.send(()).unwrap();
            }
            Ok(())
        })
        .unwrap();
    producer.join().unwrap();

    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .expect(Condition::VisibleText("never".into()))
        .send(b"never".to_vec());
    let cancel = sequence.cancellation_handle();
    let (signal, gate) = std::sync::mpsc::channel();
    let producer = std::thread::spawn(move || {
        gate.recv().unwrap();
        cancel.cancel();
    });
    let mut signal = Some(signal);
    assert!(matches!(
        sequence.run(&mut scheduler, |_, _| {
            if let Some(signal) = signal.take() {
                signal.send(()).unwrap();
            }
            Ok(())
        }),
        Err(Error::Cancelled)
    ));
    producer.join().unwrap();
    assert_eq!(sent.lock().unwrap().bytes, b"answer\r");
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn output_deferral_preserves_cancellation_and_the_total_deadline() {
    let (mut scheduler, id) = crate::automation::tests::queued_report_session();
    let mut cancelled = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .send(b"never\n".to_vec());
    let mut expired = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .send(b"never\n".to_vec());
    for sequence in [&mut cancelled, &mut expired] {
        let deadline = sequence.deadline();
        assert!(matches!(
            sequence.poll(&mut scheduler),
            Ok(Poll::Pending { deadline: due }) if due == deadline
        ));
    }
    cancelled.cancellation_handle().cancel();
    assert!(matches!(
        cancelled.poll(&mut scheduler),
        Err(Error::Cancelled)
    ));
    let deadline = expired.deadline();
    assert!(matches!(
        expired.poll_with_clock(&mut scheduler, || deadline),
        Err(Error::TimedOut)
    ));
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        0
    );
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn output_deferral_does_not_consume_the_first_input_guard() {
    let (mut scheduler, id) = crate::automation::tests::queued_report_session();
    let guard = RevisionGuard::capture(scheduler.session(id).unwrap());
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .with_guard(guard)
        .send(b"never\n".to_vec());
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Pending { .. })
    ));
    let updates = scheduler.service();
    assert!(matches!(
        sequence.poll_updates(&mut scheduler, &updates),
        Err(Error::StaleRevision { .. })
    ));
    assert!(sequence.input_receipts().is_empty());
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        0
    );
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn partial_sequence_retains_admission_receipts_after_cancellation() {
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", "while read -r line; do :; done"]);
    let session = Session::spawn_command(SessionOptions::default(), command).unwrap();
    let mut scheduler = Scheduler::default();
    let id = scheduler.insert(session).unwrap();
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .with_budget(SequenceBudget {
            actions: NonZeroUsize::new(1).unwrap(),
            bytes: NonZeroUsize::new(2).unwrap(),
        })
        .send(b"abcdef".to_vec());
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Pending { .. })
    ));
    assert_eq!(sequence.input_receipts().len(), 1);
    let receipt = sequence.input_receipts()[0];
    assert_eq!((receipt.start, receipt.end), (0, 2));
    sequence.cancellation_handle().cancel();
    for _ in 0..2 {
        assert!(matches!(
            sequence.poll(&mut scheduler),
            Err(Error::Cancelled)
        ));
        assert_eq!(sequence.input_receipts(), &[receipt]);
    }
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        2
    );
}

mod pacing;
