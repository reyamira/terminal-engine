use super::*;
use crate::{ErrorKind, HostTransport, PtySize, SessionOptions};
use std::{
    cell::RefCell,
    io::{self, Write},
    rc::Rc,
};

struct Attached(Rc<RefCell<Vec<u8>>>);
impl Write for Attached {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl HostTransport for Attached {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn attached_and_replay_reject_owned_delivery_guarantees_without_writing() {
    let written = Rc::new(RefCell::new(Vec::new()));
    let mut attached =
        Session::attach(SessionOptions::default(), Attached(written.clone())).unwrap();
    let mut replay = Session::replay(SessionOptions::default()).unwrap();
    for session in [&mut attached, &mut replay] {
        assert_eq!(
            session
                .set_transport_limits(TransportLimits::default())
                .unwrap_err()
                .kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            session
                .set_transport_budget(TransportBudget::default())
                .unwrap_err()
                .kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            session.transport_diagnostics().unwrap_err().kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            session
                .send_with_receipt(b"do not send")
                .unwrap_err()
                .kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            session
                .send_reader_with_receipt(&mut &b"do not send"[..])
                .unwrap_err()
                .kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            session
                .paste_with_receipt(&mut b"approved".to_vec(), false, 64)
                .unwrap_err()
                .kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            session.focus_with_receipt(true, 64).unwrap_err().kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            session
                .input_delivery(InputReceipt {
                    session_id: session.id(),
                    start: 0,
                    end: 1
                })
                .unwrap_err()
                .kind(),
            ErrorKind::Unsupported
        );
        session.feed(b"parsed").unwrap();
        let barrier = session.capture_output_barrier();
        assert_eq!(barrier.received_bytes, 6);
        assert!(session.output_barrier_reached(barrier).unwrap());
    }
    assert!(written.borrow().is_empty());
    assert_eq!(
        attached
            .output_barrier_reached(replay.capture_output_barrier())
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
}

#[cfg(feature = "pty")]
#[test]
fn input_receipt_and_captured_output_have_distinct_delivery_boundaries() {
    use std::{
        process::Command,
        sync::{Arc, mpsc},
        time::Duration,
    };
    use web_time::Instant;
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "read -r line; printf done"]);
    let mut session = Session::spawn_command(SessionOptions::default(), command).unwrap();
    let (sender, receiver) = mpsc::channel();
    session.set_waker(Arc::new(move || {
        let _ = sender.send(());
    }));
    session
        .set_transport_limits(TransportLimits {
            input_bytes: Some(8),
            input_spool_bytes: Some(8),
            output_bytes: Some(32),
        })
        .unwrap();
    assert_eq!(
        session
            .send_with_receipt(b"too many bytes")
            .unwrap_err()
            .kind(),
        ErrorKind::LimitExceeded
    );
    let receipt = session
        .send_reader_with_receipt(&mut &b"hello\n"[..])
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while session.input_delivery(receipt).unwrap().state == InputDeliveryState::Pending
        || session.pending_output_bytes() == 0
    {
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    let delivery = session.input_delivery(receipt).unwrap();
    assert_eq!(delivery.state, InputDeliveryState::Delivered);
    assert_eq!(delivery.delivered_bytes, 6);
    let barrier = session.capture_output_barrier();
    assert!(!session.output_barrier_reached(barrier).unwrap());
    while !session.output_barrier_reached(barrier).unwrap() {
        assert!(session.consume_output().unwrap() > 0);
    }
    assert!(session.screen_text().unwrap().contains("hello"));
}

#[cfg(feature = "pty")]
fn waiting_session() -> Session {
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", "while read -r line; do :; done"]);
    Session::spawn_command(SessionOptions::default(), command).unwrap()
}

#[cfg(feature = "pty")]
#[test]
fn typed_admission_rejects_entire_paste_and_preserves_reviewed_state() {
    let mut session = waiting_session();
    session
        .terminal
        .set_mode(libghostty_vt::mode::Mode::BRACKETED_PASTE, true)
        .unwrap();
    session.set_preedit("composition").unwrap();
    let mut bytes = b"a\nb".to_vec();
    assert_eq!(
        session
            .paste_with_receipt(&mut bytes, false, 64)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput,
    );
    assert_eq!(
        session.paste_with_receipt(&mut bytes, true, 14).unwrap(),
        None
    );
    session
        .set_transport_limits(TransportLimits {
            input_bytes: Some(0),
            input_spool_bytes: Some(0),
            output_bytes: None,
        })
        .unwrap();
    assert_eq!(
        session
            .paste_with_receipt(&mut bytes, true, 64)
            .unwrap_err()
            .kind(),
        ErrorKind::LimitExceeded,
    );
    assert_eq!(
        session
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        0
    );
    assert_eq!(session.info().preedit, "composition");
    session
        .set_transport_limits(TransportLimits::default())
        .unwrap();
    let receipt = session
        .paste_with_receipt(&mut bytes, true, 64)
        .unwrap()
        .unwrap();
    assert_eq!((receipt.start, receipt.end), (0, 15));
    assert!(session.info().preedit.is_empty());
    let focus = session.focus_with_receipt(true, 0).unwrap().unwrap();
    assert_eq!((focus.start, focus.end), (15, 15));
}

#[cfg(all(feature = "pty", feature = "recording"))]
#[test]
fn receipt_inputs_share_stream_and_recording_consent_without_rejected_prefixes() {
    for consent in [false, true] {
        let mut session = waiting_session();
        let observed = Rc::new(RefCell::new(Vec::new()));
        let sink = observed.clone();
        session
            .start_stream(
                crate::stream::Options {
                    input: consent,
                    ..Default::default()
                },
                move |event: crate::stream::Event<'_>| {
                    if let crate::stream::Data::Input(origin, bytes) = event.data {
                        assert_eq!(origin, crate::stream::InputOrigin::Raw);
                        sink.borrow_mut().extend_from_slice(bytes);
                    }
                    Ok(())
                },
            )
            .unwrap();
        session
            .start_recording(crate::recording::Options {
                record_input: consent,
                checkpoint_interval: std::time::Duration::ZERO,
            })
            .unwrap();
        session.send(b"ordinary").unwrap();
        session.set_preedit("composing").unwrap();
        session.send_with_receipt(b"receipt").unwrap();
        assert!(session.frame().unwrap().preedit.is_empty());
        let streamed = vec![b'x'; 64 * 1024 + 1];
        session
            .send_reader_with_receipt(&mut streamed.as_slice())
            .unwrap();
        struct FailedReader;
        impl Read for FailedReader {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::InvalidData.into())
            }
        }
        let before = session
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes;
        assert_eq!(
            session
                .send_reader_with_receipt(&mut (&b"discard"[..]).chain(FailedReader))
                .unwrap_err()
                .kind(),
            ErrorKind::Io(io::ErrorKind::InvalidData)
        );
        assert_eq!(
            session
                .transport_diagnostics()
                .unwrap()
                .accepted_input_bytes,
            before
        );
        session.stop_stream().unwrap();
        let recording = session.stop_recording().unwrap();
        let recorded = recording
            .events()
            .iter()
            .filter_map(|event| match &event.kind {
                crate::recording::Event::Input { bytes } => Some(bytes.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        let expected = if consent {
            [b"ordinaryreceipt".as_slice(), streamed.as_slice()].concat()
        } else {
            Vec::new()
        };
        assert_eq!(*observed.borrow(), expected);
        assert_eq!(recorded, expected);
    }
}

#[cfg(feature = "pty")]
#[test]
fn capture_failure_keeps_admission_receipt_and_rejects_new_input_before_delivery() {
    let mut session = waiting_session();
    for reader in [false, true] {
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
        let before = session
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes;
        let receipt = if reader {
            session.send_reader_with_receipt(&mut &b"once"[..])
        } else {
            session.send_with_receipt(b"once")
        }
        .unwrap();
        assert_eq!((receipt.start, receipt.end), (before, before + 4));
        assert_eq!(session.input_delivery(receipt).unwrap().accepted_bytes, 4);
        assert_eq!(
            session
                .send_with_receipt(b"must not send")
                .unwrap_err()
                .kind(),
            ErrorKind::Io(io::ErrorKind::Other)
        );
        assert_eq!(
            session
                .transport_diagnostics()
                .unwrap()
                .accepted_input_bytes,
            before + 4
        );
        session.finish_tick().unwrap();
        session.stop_stream().unwrap();
    }
}

#[test]
fn tracked_attached_input_preserves_host_writes_without_delivery_claims() {
    let written = Rc::new(RefCell::new(Vec::new()));
    let mut session =
        Session::attach(SessionOptions::default(), Attached(written.clone())).unwrap();
    assert_eq!(session.send_tracked(b"once").unwrap(), None);
    assert_eq!(&*written.borrow(), b"once");
}

#[cfg(feature = "pty")]
#[test]
fn deserialized_receipts_validate_session_and_admitted_range() {
    let mut session = waiting_session();
    let other = waiting_session();
    let receipt = session.send_tracked(b"once").unwrap().unwrap();
    let encoded = serde_json::to_value(receipt).unwrap();
    let decoded: InputReceipt = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(decoded, receipt);
    assert_eq!(session.input_delivery(decoded).unwrap().accepted_bytes, 4);
    for (field, value) in [
        ("session_id", serde_json::to_value(other.id()).unwrap()),
        ("start", serde_json::json!(receipt.end + 1)),
        ("end", serde_json::json!(receipt.end + 1)),
    ] {
        let mut forged = encoded.clone();
        forged[field] = value;
        let forged = serde_json::from_value(forged).unwrap();
        assert_eq!(
            session.input_delivery(forged).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
    assert_eq!(
        other.input_delivery(receipt).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        serde_json::to_value(InputDeliveryState::Delivered).unwrap(),
        serde_json::json!("delivered")
    );
}
