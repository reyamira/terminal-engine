use super::*;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

#[test]
fn queued_submissions_preserve_order_and_rearm_after_consumption() {
    let (input, mut consumer) = channel().unwrap();
    input.submit(b"first").unwrap();
    struct FailedReader;
    impl Read for FailedReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::InvalidData.into())
        }
    }
    let mut failed = (&b"discard"[..]).chain(FailedReader);
    assert_eq!(
        input.submit_reader(&mut failed).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    input
        .submit_reader(
            &mut io::repeat(b'.')
                .take((CHUNK_BYTES - 5) as u64)
                .chain(&b"second"[..]),
        )
        .unwrap();
    let bytes = consumer.next_chunk().unwrap().unwrap();
    assert_eq!(&bytes[..5], b"first");
    assert_eq!(bytes.len(), CHUNK_BYTES);
    assert!(bytes[5..].iter().all(|byte| *byte == b'.'));
    consumer.recycle(bytes);
    input.submit(b"tail").unwrap();
    let bytes = consumer.next_chunk().unwrap().unwrap();
    assert_eq!(&bytes, b"secondtail");
    consumer.recycle(bytes);
    consumer.drain_notification().unwrap();
    assert_eq!(
        poll(
            &mut [PollFd::new(consumer.as_fd(), PollFlags::POLLIN)],
            PollTimeout::ZERO
        )
        .unwrap(),
        0
    );
    input.submit(b"third").unwrap();
    assert_eq!(
        poll(
            &mut [PollFd::new(consumer.as_fd(), PollFlags::POLLIN)],
            PollTimeout::ZERO
        )
        .unwrap(),
        1
    );
    consumer.drain_notification().unwrap();
    assert_eq!(consumer.next_chunk().unwrap().unwrap(), b"third");
}

#[test]
fn streamed_overflow_rolls_back_and_delivery_controls_input_capacity() {
    let (input, mut consumer) = channel().unwrap();
    input.set_limits(TransportLimits {
        input_bytes: Some(4),
        input_spool_bytes: Some(4),
        ..Default::default()
    });
    assert_eq!(
        input
            .submit_reader(&mut io::repeat(b'x'))
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(input.diagnostics().usage.input_bytes, 0);
    assert_eq!(input.diagnostics().accepted_input_bytes, 0);
    assert!(consumer.next_chunk().unwrap().is_none());
    assert_eq!(input.submit_receipt(b"abcd").unwrap(), (0, 4));
    assert_eq!(consumer.next_chunk().unwrap().unwrap(), b"abcd");
    assert_eq!(input.diagnostics().usage.input_spool_bytes, 0);
    assert_eq!(
        input.submit(b"e").unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    consumer.delivered(2);
    assert_eq!(input.submit_receipt(b"ef").unwrap(), (4, 6));
    assert_eq!(input.diagnostics().delivered_input_bytes, 2);
    consumer.close();
    assert!(input.diagnostics().input_closed);
    assert_eq!(input.diagnostics().usage.input_bytes, 0);
    assert_eq!(
        input.submit(b"g").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
}

#[test]
fn aggregate_capacity_wakes_other_sessions_and_releases_on_close() {
    let budget = TransportBudget::new(TransportLimits {
        input_bytes: Some(3),
        input_spool_bytes: Some(3),
        ..Default::default()
    });
    let (first, mut consumer) = channel().unwrap();
    let (second, _other) = channel().unwrap();
    first.set_budget(budget.clone()).unwrap();
    second.set_budget(budget.clone()).unwrap();
    let wakes = Arc::new(AtomicU64::new(0));
    let count = wakes.clone();
    second.set_waker(Arc::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
    }));
    first.submit(b"abc").unwrap();
    assert_eq!(
        second.submit(b"d").unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    consumer.next_chunk().unwrap();
    consumer.delivered(1);
    assert!(wakes.load(Ordering::Relaxed) > 0);
    second.submit(b"d").unwrap();
    consumer.close();
    assert_eq!(budget.diagnostics().input_bytes, 1);
    assert_eq!(budget.diagnostics().input_spool_bytes, 1);
}

#[test]
fn closure_during_stream_staging_discards_reservations() {
    let (input, consumer) = channel().unwrap();
    let budget = TransportBudget::new(TransportLimits {
        input_bytes: Some(8),
        input_spool_bytes: Some(8),
        ..Default::default()
    });
    input.set_budget(budget.clone()).unwrap();
    struct ClosingReader {
        input: Input,
        calls: usize,
    }
    impl Read for ClosingReader {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.calls == 1 {
                bytes[0] = b'a';
                return Ok(1);
            }
            self.input.close();
            Ok(0)
        }
    }
    assert_eq!(
        input
            .submit_reader(&mut ClosingReader {
                input: input.clone(),
                calls: 0
            })
            .unwrap_err()
            .kind(),
        io::ErrorKind::BrokenPipe
    );
    assert_eq!(budget.diagnostics().input_bytes, 0);
    assert_eq!(budget.diagnostics().input_spool_bytes, 0);
    assert_eq!(input.diagnostics().accepted_input_bytes, 0);
    drop(consumer);
}

#[test]
fn bounded_spool_compacts_without_changing_unread_bytes() {
    let (input, mut consumer) = channel().unwrap();
    input.set_limits(TransportLimits {
        input_spool_bytes: Some((CHUNK_BYTES * 2) as u64),
        ..Default::default()
    });
    input.submit(&vec![b'a'; CHUNK_BYTES + 17]).unwrap();
    let bytes = consumer.next_chunk().unwrap().unwrap();
    consumer.delivered(bytes.len());
    input.submit(&vec![b'b'; CHUNK_BYTES]).unwrap();
    assert_eq!(
        input
            .shared
            .queue
            .lock()
            .unwrap()
            .spool
            .metadata()
            .unwrap()
            .len(),
        (CHUNK_BYTES + 17) as u64
    );
    let bytes = consumer.next_chunk().unwrap().unwrap();
    assert_eq!(&bytes[..17], &[b'a'; 17]);
    assert!(bytes[17..].iter().all(|byte| *byte == b'b'));
}

#[test]
fn failed_spool_rollback_closes_admission_and_holds_capacity_until_file_release() {
    let (input, consumer) = channel().unwrap();
    let budget = TransportBudget::new(TransportLimits {
        input_spool_bytes: Some(1),
        ..Default::default()
    });
    input.set_budget(budget.clone()).unwrap();
    input.shared.queue.lock().unwrap().spool = File::open("/dev/null").unwrap();
    assert!(input.submit(b"x").is_err());
    assert!(input.diagnostics().input_closed);
    assert!(input.check_error().is_err());
    assert_eq!(input.diagnostics().accepted_input_bytes, 0);
    assert_eq!(
        input.submit(b"x").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert_eq!(budget.diagnostics().input_bytes, 0);
    assert_eq!(budget.diagnostics().input_spool_bytes, 1);
    drop(consumer);
    drop(input);
    assert_eq!(budget.diagnostics().input_spool_bytes, 0);
}
