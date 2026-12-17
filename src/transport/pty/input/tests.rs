use super::*;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use std::fs::File;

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
fn consumed_prefix_counts_until_its_file_is_reclaimed() {
    let (input, mut consumer) = channel().unwrap();
    input.set_limits(TransportLimits {
        input_spool_bytes: Some((CHUNK_BYTES * 2) as u64),
        ..Default::default()
    });
    input.submit(&vec![b'a'; CHUNK_BYTES + 17]).unwrap();
    let bytes = consumer.next_chunk().unwrap().unwrap();
    consumer.delivered(bytes.len());
    assert_eq!(
        input.diagnostics().usage.input_spool_bytes,
        (CHUNK_BYTES + 17) as u64
    );
    assert_eq!(
        input.submit(&vec![b'b'; CHUNK_BYTES]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(consumer.next_chunk().unwrap().unwrap(), &[b'a'; 17]);
    assert_eq!(input.diagnostics().usage.input_spool_bytes, 0);
    input.submit(&vec![b'b'; CHUNK_BYTES]).unwrap();
    assert_eq!(
        input.shared.queue.lock().unwrap().file_lengths(),
        vec![CHUNK_BYTES as u64]
    );
}

#[test]
fn failed_spool_rollback_closes_admission_and_releases_closed_files() {
    let (input, consumer) = channel().unwrap();
    let budget = TransportBudget::new(TransportLimits {
        input_spool_bytes: Some(2),
        ..Default::default()
    });
    input.set_budget(budget.clone()).unwrap();
    input.submit(b"a").unwrap();
    input
        .shared
        .queue
        .lock()
        .unwrap()
        .replace_tail(File::open("/dev/null").unwrap());
    assert!(input.submit(b"x").is_err());
    assert!(input.diagnostics().input_closed);
    assert!(input.check_error().is_err());
    assert_eq!(input.diagnostics().accepted_input_bytes, 1);
    assert_eq!(
        input.submit(b"x").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert_eq!(budget.diagnostics().input_bytes, 0);
    assert_eq!(budget.diagnostics().input_spool_bytes, 0);
    drop(consumer);
    drop(input);
    assert_eq!(budget.diagnostics().input_spool_bytes, 0);
}

#[test]
fn small_submissions_share_a_tail_file() {
    let (input, mut consumer) = channel().unwrap();
    for _ in 0..4096 {
        input.submit(b"x").unwrap();
    }
    assert_eq!(
        input.shared.queue.lock().unwrap().file_lengths(),
        vec![4096]
    );
    assert_eq!(consumer.next_chunk().unwrap().unwrap(), vec![b'x'; 4096]);
}

#[test]
fn aggregate_spool_accounts_for_retained_prefixes_across_queues() {
    let bytes = spool::SEGMENT_BYTES as u64;
    let budget = TransportBudget::new(TransportLimits {
        input_spool_bytes: Some(bytes + CHUNK_BYTES as u64),
        ..Default::default()
    });
    let (first, mut consumer) = channel().unwrap();
    let (second, mut other) = channel().unwrap();
    first.set_budget(budget.clone()).unwrap();
    second.set_budget(budget.clone()).unwrap();
    first
        .submit_reader(&mut io::repeat(b'a').take(bytes))
        .unwrap();
    let chunk = consumer.next_chunk().unwrap().unwrap();
    consumer.delivered(chunk.len());
    assert_eq!(budget.diagnostics().input_spool_bytes, bytes);
    second.submit(&vec![b'b'; CHUNK_BYTES]).unwrap();
    assert_eq!(
        first.submit(b"c").unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        budget.diagnostics().input_spool_bytes,
        bytes + CHUNK_BYTES as u64
    );
    while let Some(chunk) = consumer.next_chunk().unwrap() {
        assert!(chunk.iter().all(|byte| *byte == b'a'));
        consumer.delivered(chunk.len());
        consumer.recycle(chunk);
    }
    assert_eq!(budget.diagnostics().input_spool_bytes, CHUNK_BYTES as u64);
    first.submit(b"c").unwrap();
    assert_eq!(
        other.next_chunk().unwrap().unwrap(),
        vec![b'b'; CHUNK_BYTES]
    );
    assert_eq!(budget.diagnostics().input_spool_bytes, 1);
}

#[test]
fn segmented_reader_rollback_and_receipts_preserve_prior_submissions() {
    struct FailedReader;
    impl Read for FailedReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::InvalidData.into())
        }
    }
    let (input, mut consumer) = channel().unwrap();
    let prefix = spool::SEGMENT_BYTES as u64 - 3;
    input
        .submit_reader(&mut io::repeat(b'a').take(prefix))
        .unwrap();
    let budget = input.diagnostics().usage;
    assert_eq!(
        input
            .submit_reader(&mut io::repeat(b'x').take(10).chain(FailedReader))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(input.diagnostics().usage.input_bytes, budget.input_bytes);
    assert_eq!(
        input.diagnostics().usage.input_spool_bytes,
        budget.input_spool_bytes
    );
    assert_eq!(
        input.shared.queue.lock().unwrap().file_lengths(),
        vec![prefix]
    );
    let mut observed = Vec::new();
    let suffix = CHUNK_BYTES as u64 + 9;
    let receipt = input
        .submit_reader_receipt_observed(&mut io::repeat(b'b').take(suffix), |reader| {
            reader.read_to_end(&mut observed).unwrap();
        })
        .unwrap();
    assert_eq!(receipt, (prefix, prefix + suffix));
    assert_eq!(observed, vec![b'b'; suffix as usize]);
    let mut delivered = Vec::new();
    while let Some(chunk) = consumer.next_chunk().unwrap() {
        delivered.extend_from_slice(&chunk);
        consumer.delivered(chunk.len());
        consumer.recycle(chunk);
    }
    assert_eq!(&delivered[..prefix as usize], vec![b'a'; prefix as usize]);
    assert_eq!(&delivered[prefix as usize..], observed);
    assert_eq!(input.diagnostics().usage.input_spool_bytes, 0);
    assert_eq!(input.diagnostics().delivered_input_bytes, prefix + suffix);
}

#[test]
#[ignore = "timing case: cargo test --lib pty::input::tests::small_append_with_backlog -- --ignored --nocapture"]
fn small_append_with_backlog() {
    use std::time::Instant;
    const APPEND_BYTES: usize = 64;
    const BATCHES: usize = 64;
    for backlog in [spool::SEGMENT_BYTES, spool::SEGMENT_BYTES * 8] {
        let (input, mut consumer) = channel().unwrap();
        input.set_limits(TransportLimits {
            input_spool_bytes: Some((backlog + spool::SEGMENT_BYTES) as u64),
            ..Default::default()
        });
        input
            .submit_reader(&mut io::repeat(b'a').take(backlog as u64))
            .unwrap();
        let start = Instant::now();
        for _ in 0..BATCHES {
            let chunk = consumer.next_chunk().unwrap().unwrap();
            consumer.delivered(chunk.len());
            consumer.recycle(chunk);
            for _ in 0..CHUNK_BYTES / APPEND_BYTES {
                input.submit(&[b'b'; APPEND_BYTES]).unwrap();
            }
        }
        let elapsed = start.elapsed();
        let appends = BATCHES * (CHUNK_BYTES / APPEND_BYTES);
        eprintln!(
            "backlog={backlog} appends={appends} elapsed={elapsed:?} ns/append={}",
            elapsed.as_nanos() / appends as u128
        );
        assert_eq!(input.shared.queue.lock().unwrap().len(), backlog as u64);
    }
}

#[test]
fn closed_input_discards_automatic_reports_but_rejects_explicit_input() {
    use crate::transport::Outbound;
    use std::sync::atomic::AtomicI32;
    let (input, consumer) = channel().unwrap();
    let outbound = Outbound::Owned(input, Arc::new(AtomicI32::new(-1)));
    consumer.close();
    assert!(!outbound.report(b"\x1b[1;1R").unwrap());
    assert_eq!(
        outbound.submit(b"explicit").unwrap_err().kind(),
        crate::ErrorKind::Io(io::ErrorKind::BrokenPipe),
    );
}
