use super::Notification;
use crate::session::transport::{Account, Kind, TransportBudget, TransportLimits, Wake};
use std::{
    collections::VecDeque,
    io::{self, Read},
    os::fd::{AsFd, BorrowedFd},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use web_time::Instant;

// A working buffer size, not an output or queue limit.
const CHUNK_BYTES: usize = 64 * 1024;
type Waker = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct Chunk {
    pub(crate) bytes: Vec<u8>,
    pub(crate) used: usize,
    // Preserve the read boundaries even when the worker coalesces short reads.
    pub(crate) reads: Vec<(usize, Instant)>,
}

struct Queue {
    ready: VecDeque<Chunk>,
    spare: Vec<Chunk>,
    bytes: usize,
    target: usize,
    max_bytes: Option<usize>,
    received_bytes: u64,
    backpressure_events: u64,
    backpressure_duration: Duration,
    full_since: Option<Instant>,
    produced: usize,
    sealed: bool,
    closed: bool,
    waker: Option<Waker>,
    wake_pending: bool,
    generation: u64,
    delivery: Option<u64>,
    account: Account,
}

impl Queue {
    fn update_pressure(&mut self) {
        let full = !self.closed
            && (self.bytes >= self.target || self.account.available(Kind::Output) == 0);
        match (full, self.full_since) {
            (true, None) => {
                self.backpressure_events = self.backpressure_events.saturating_add(1);
                self.full_since = Some(Instant::now());
            }
            (false, Some(start)) => {
                self.backpressure_duration =
                    self.backpressure_duration.saturating_add(start.elapsed());
                self.full_since = None;
            }
            _ => {}
        }
    }
}

struct Shared {
    queue: Mutex<Queue>,
    activity: Condvar,
    capacity: Notification,
    capacity_wake: Mutex<Option<Wake>>,
    applied: AtomicU64,
}

#[derive(Clone)]
pub(super) struct Output(Arc<Shared>);

impl Output {
    pub(super) fn new() -> io::Result<Self> {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                ready: VecDeque::new(),
                spare: Vec::new(),
                bytes: 0,
                target: CHUNK_BYTES,
                max_bytes: None,
                received_bytes: 0,
                backpressure_events: 0,
                backpressure_duration: Duration::ZERO,
                full_since: None,
                produced: 0,
                sealed: true,
                closed: false,
                waker: None,
                wake_pending: false,
                generation: 0,
                delivery: None,
                account: Account::default(),
            }),
            activity: Condvar::new(),
            capacity: Notification::new()?,
            capacity_wake: Mutex::new(None),
            applied: AtomicU64::new(0),
        });
        let weak = Arc::downgrade(&shared);
        let wake: Wake = Arc::new(move || {
            if let Some(shared) = weak.upgrade() {
                shared.capacity.notify();
            }
        });
        shared
            .queue
            .lock()
            .unwrap()
            .account
            .local
            .register(&wake, Kind::Output);
        *shared.capacity_wake.lock().unwrap() = Some(wake);
        Ok(Self(shared))
    }

    pub(super) fn set_waker(&self, waker: Waker) {
        let ready = {
            let mut queue = self.0.queue.lock().unwrap();
            queue.waker = Some(waker.clone());
            let ready = queue.bytes != 0 || queue.closed || queue.wake_pending;
            queue.wake_pending = false;
            ready
        };
        // Publishing the callback and checking readiness share the producer lock.
        if ready {
            waker();
        }
    }

    pub(super) fn set_transport_limits(&self, limits: TransportLimits) {
        let budget = self.0.queue.lock().unwrap().account.local.clone();
        budget.set_limits(limits);
        self.0.capacity.notify();
    }

    pub(super) fn set_budget(
        &self,
        budget: TransportBudget,
    ) -> io::Result<Option<TransportBudget>> {
        let mut queue = self.0.queue.lock().unwrap();
        if queue
            .account
            .aggregate
            .as_ref()
            .is_some_and(|old| old.same_account(&budget))
        {
            return Ok(None);
        }
        if !budget.reserve(Kind::Output, queue.bytes as u64) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "aggregate output admission capacity exceeded",
            ));
        }
        let old = queue.account.aggregate.replace(budget.clone());
        if let Some(old) = &old {
            old.release(Kind::Output, queue.bytes as u64);
        }
        if let Some(wake) = &*self.0.capacity_wake.lock().unwrap() {
            budget.register(wake, Kind::Output);
        }
        drop(queue);
        self.0.capacity.notify();
        Ok(old)
    }

    pub(super) fn received_bytes(&self) -> u64 {
        self.0.queue.lock().unwrap().received_bytes
    }
    pub(super) fn applied_bytes(&self) -> u64 {
        self.0.applied.load(Ordering::Acquire)
    }
    pub(super) fn applied(&self, bytes: usize) {
        self.0.applied.fetch_add(bytes as u64, Ordering::Release);
    }

    pub(super) fn take_delivery(&self, enabled: bool) -> u64 {
        let mut queue = self.0.queue.lock().unwrap();
        std::mem::replace(&mut queue.delivery, enabled.then_some(0)).unwrap_or_default()
    }

    pub(super) fn delivered(&self, bytes: usize) {
        let notify = {
            let mut queue = self.0.queue.lock().unwrap();
            let Some(count) = &mut queue.delivery else {
                return;
            };
            let first = *count == 0;
            *count += bytes as u64;
            first
        };
        if notify {
            self.wake();
        }
    }

    pub(super) fn wake(&self) {
        let waker = {
            let mut queue = self.0.queue.lock().unwrap();
            queue.generation = queue.generation.wrapping_add(1);
            self.0.activity.notify_all();
            // Child exit can precede host callback registration, even when a
            // descendant keeps the PTY open without producing any output.
            if queue.waker.is_none() {
                queue.wake_pending = true;
            }
            queue.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.0.queue.lock().unwrap().generation
    }

    pub(super) fn wait(&self, generation: u64, deadline: Instant) {
        let mut queue = self.0.queue.lock().unwrap();
        while queue.generation == generation {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            queue = self.0.activity.wait_timeout(queue, remaining).unwrap().0;
        }
    }

    /// Bytes received between owner turns equal observed throughput multiplied
    /// by consumer delay. Smooth that byte demand, not separate rate and delay
    /// averages whose product can explode after an idle gap. Two intervals of
    /// demand absorb scheduling jitter without imposing a chunk-count ceiling.
    pub(super) fn begin_service(&self) -> usize {
        let mut queue = self.0.queue.lock().unwrap();
        if queue.produced != 0 {
            let desired = queue.produced.saturating_mul(2).max(CHUNK_BYTES);
            let was_full = queue.bytes >= queue.target;
            if desired >= queue.target {
                queue.target += (desired - queue.target) / 4;
            } else {
                queue.target -= (queue.target - desired) / 4;
            }
            if let Some(max) = queue.max_bytes {
                queue.target = queue.target.min(max);
            }
            queue.update_pressure();
            if was_full && queue.bytes < queue.target {
                self.0.capacity.notify();
            }
        }
        queue.produced = 0;
        // Seal the snapshot's tail. Later arrivals get a different buffer, so
        // they cannot enlarge this owner turn while it parses earlier chunks.
        queue.sealed = true;
        let retained = queue.target / CHUNK_BYTES + 1;
        queue.spare.truncate(retained);
        queue.bytes
    }

    pub(super) fn finished(&self) -> bool {
        let queue = self.0.queue.lock().unwrap();
        queue.closed && queue.bytes == 0
    }
    pub(super) fn bytes(&self) -> usize {
        self.0.queue.lock().unwrap().bytes
    }

    pub(super) fn max_bytes(&self) -> Option<std::num::NonZeroUsize> {
        self.0
            .queue
            .lock()
            .unwrap()
            .max_bytes
            .and_then(std::num::NonZeroUsize::new)
    }

    pub(super) fn set_max_bytes(&self, max: Option<std::num::NonZeroUsize>) {
        let mut queue = self.0.queue.lock().unwrap();
        let was_full = queue.bytes >= queue.target;
        queue.max_bytes = max.map(std::num::NonZeroUsize::get);
        queue.target = queue
            .target
            .max(CHUNK_BYTES)
            .min(queue.max_bytes.unwrap_or(usize::MAX));
        queue.update_pressure();
        if was_full && queue.bytes < queue.target {
            self.0.capacity.notify();
        }
        // Do not retain an old high-water allocation after lowering the cap.
        let retained = queue.target / CHUNK_BYTES + 1;
        queue.spare.truncate(retained);
    }

    pub(super) fn stats(&self) -> crate::session::resources::OutputBufferStats {
        let mut queue = self.0.queue.lock().unwrap();
        queue.update_pressure();
        let allocated_buffer_bytes =
            queue
                .ready
                .iter()
                .chain(&queue.spare)
                .fold(0usize, |sum, chunk| {
                    sum.saturating_add(chunk.bytes.capacity())
                        .saturating_add(chunk.reads.capacity() * size_of::<(usize, Instant)>())
                });
        crate::session::resources::OutputBufferStats {
            queued_bytes: queue.bytes,
            target_bytes: queue.target,
            max_bytes: queue.max_bytes,
            allocated_buffer_bytes,
            received_bytes: queue.received_bytes,
            backpressured: queue.full_since.is_some(),
            backpressure_events: queue.backpressure_events,
            backpressure_duration: queue.backpressure_duration.saturating_add(
                queue
                    .full_since
                    .map_or(Duration::ZERO, |start| start.elapsed()),
            ),
        }
    }

    pub(super) fn take(&self) -> Option<Chunk> {
        let mut queue = self.0.queue.lock().unwrap();
        let chunk = queue.ready.pop_front()?;
        let was_full = queue.bytes >= queue.target;
        queue.bytes -= chunk.used;
        queue.account.release(Kind::Output, chunk.used as u64);
        queue.update_pressure();
        if queue.ready.is_empty() {
            queue.sealed = true;
        }
        if was_full && queue.bytes < queue.target {
            self.0.capacity.notify();
        }
        let wake = queue.account.wakes(Kind::Output);
        drop(queue);
        wake();
        Some(chunk)
    }

    pub(super) fn recycle(&self, mut chunk: Chunk) {
        chunk.used = 0;
        chunk.reads.clear();
        // Do not retain a large timestamp allocation after unusually fragmented output.
        if chunk.reads.capacity() * size_of::<(usize, Instant)>() > CHUNK_BYTES {
            chunk.reads = Vec::new();
        }
        let mut queue = self.0.queue.lock().unwrap();
        if queue.spare.len() <= queue.target / CHUNK_BYTES {
            queue.spare.push(chunk);
        }
    }
    pub(super) fn can_read(&self) -> bool {
        let queue = self.0.queue.lock().unwrap();
        !queue.closed && queue.bytes < queue.target && queue.account.available(Kind::Output) != 0
    }

    /// Read directly into the reusable queue tail. The descriptor must be
    /// nonblocking: the owner never waits behind a blocking OS read.
    pub(super) fn read(&self, reader: &mut impl Read) -> io::Result<Option<usize>> {
        let mut queue = self.0.queue.lock().unwrap();
        if queue.closed || queue.bytes >= queue.target {
            return Ok(None);
        }
        let allowed = (queue.target - queue.bytes)
            .min(CHUNK_BYTES)
            .min(queue.account.available(Kind::Output).min(usize::MAX as u64) as usize);
        // Shared credit can disappear between availability checks. Never
        // read an empty slice: the worker would mistake its zero for EOF.
        if allowed == 0 || !queue.account.reserve(Kind::Output, allowed as u64) {
            return Ok(None);
        }
        let new = queue.sealed
            || queue
                .ready
                .back()
                .is_none_or(|chunk| chunk.used == chunk.bytes.len());
        if new {
            let chunk = queue.spare.pop().unwrap_or_else(|| Chunk {
                bytes: vec![0; CHUNK_BYTES],
                used: 0,
                reads: Vec::new(),
            });
            queue.ready.push_back(chunk);
            queue.sealed = false;
        }
        let chunk = queue.ready.back_mut().unwrap();
        let end = chunk.bytes.len().min(chunk.used.saturating_add(allowed));
        let result = reader.read(&mut chunk.bytes[chunk.used..end]);
        let waker = match &result {
            Ok(count) if *count != 0 => {
                chunk.used += *count;
                chunk.reads.push((chunk.used, Instant::now()));
                let empty = queue.bytes == 0;
                queue.produced = queue.produced.saturating_add(*count);
                queue.bytes += *count;
                queue.received_bytes = queue.received_bytes.saturating_add(*count as u64);
                empty.then(|| queue.waker.clone()).flatten()
            }
            _ => {
                if new {
                    let chunk = queue.ready.pop_back().unwrap();
                    queue.spare.push(chunk);
                    queue.sealed = true;
                }
                None
            }
        };
        let read = result.as_ref().copied().unwrap_or(0);
        if read != 0 {
            queue.generation = queue.generation.wrapping_add(1);
            self.0.activity.notify_all();
        }
        queue.account.release(Kind::Output, (allowed - read) as u64);
        queue.update_pressure();
        let capacity_wake = queue.account.wakes(Kind::Output);
        drop(queue);
        if read < allowed {
            capacity_wake();
        }
        // Publish data before notifying; never enter a host callback under the
        // queue lock. Consuming and rearming use this same lock.
        if let Some(waker) = waker {
            waker();
        }
        result.map(Some)
    }

    pub(super) fn finish(&self) {
        {
            let mut queue = self.0.queue.lock().unwrap();
            queue.closed = true;
            queue.update_pressure();
        }
        self.wake();
    }

    pub(super) fn drain_notification(&self) -> io::Result<()> {
        self.0.capacity.drain()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let queue = self.queue.get_mut().unwrap();
        queue.account.release(Kind::Output, queue.bytes as u64);
        queue.account.wakes(Kind::Output)();
    }
}

impl AsFd for Output {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.capacity.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::num::NonZeroUsize;

    #[test]
    fn capped_output_rearms_and_reports_real_backpressure() {
        let output = Output::new().unwrap();
        output.set_max_bytes(NonZeroUsize::new(3));
        let mut input = &b"abcdef"[..];
        assert_eq!(output.read(&mut input).unwrap(), Some(3));
        assert_eq!(output.read(&mut input).unwrap(), None);
        let stats = output.stats();
        assert_eq!(stats.queued_bytes, 3);
        assert_eq!(stats.received_bytes, 3);
        assert!(stats.backpressured);
        assert_eq!(stats.backpressure_events, 1);
        let mut ready = [PollFd::new(output.as_fd(), PollFlags::POLLIN)];
        assert_eq!(poll(&mut ready, PollTimeout::ZERO).unwrap(), 0);
        let chunk = output.take().unwrap();
        assert_eq!(&chunk.bytes[..chunk.used], b"abc");
        output.recycle(chunk);
        assert_eq!(poll(&mut ready, PollTimeout::ZERO).unwrap(), 1);
        output.drain_notification().unwrap();
        assert_eq!(poll(&mut ready, PollTimeout::ZERO).unwrap(), 0);
        assert!(!output.stats().backpressured);
        assert_eq!(output.read(&mut input).unwrap(), Some(3));
        assert_eq!(output.stats().backpressure_events, 2);
        output.set_max_bytes(NonZeroUsize::new(8));
        assert!(!output.stats().backpressured);
        assert_eq!(output.stats().target_bytes, 8);
    }

    #[test]
    fn aggregate_output_capacity_rearms_other_queues_and_releases_on_drop() {
        let budget = TransportBudget::new(TransportLimits {
            output_bytes: Some(3),
            ..Default::default()
        });
        let first = Output::new().unwrap();
        let second = Output::new().unwrap();
        first.set_budget(budget.clone()).unwrap();
        second.set_budget(budget.clone()).unwrap();
        first.drain_notification().unwrap();
        second.drain_notification().unwrap();
        assert_eq!(first.read(&mut &b"abcd"[..]).unwrap(), Some(3));
        assert_eq!(second.read(&mut &b"x"[..]).unwrap(), None);
        assert!(second.stats().backpressured);
        let chunk = first.take().unwrap();
        assert_eq!(budget.diagnostics().output_bytes, 0);
        assert_eq!(
            poll(
                &mut [PollFd::new(second.as_fd(), PollFlags::POLLIN)],
                PollTimeout::ZERO
            )
            .unwrap(),
            1
        );
        assert!(!second.stats().backpressured);
        assert_eq!(second.read(&mut &b"xy"[..]).unwrap(), Some(2));
        assert!(!second.stats().backpressured);
        assert_eq!(budget.diagnostics().output_bytes, 2);
        first.recycle(chunk);
        drop(second);
        assert_eq!(budget.diagnostics().output_bytes, 0);
    }

    #[test]
    fn contested_aggregate_credit_never_reads_false_eof() {
        let budget = TransportBudget::new(TransportLimits {
            output_bytes: Some(1),
            ..Default::default()
        });
        let gate = Arc::new(std::sync::Barrier::new(4));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let budget = budget.clone();
                let gate = gate.clone();
                std::thread::spawn(move || {
                    let output = Output::new().unwrap();
                    output.set_budget(budget).unwrap();
                    let mut reader = io::repeat(b'x');
                    gate.wait();
                    for _ in 0..1000 {
                        if let Some(count) = output.read(&mut reader).unwrap() {
                            assert_eq!(count, 1, "exhausted admission is not transport EOF");
                            let chunk = output.take().unwrap();
                            assert_eq!(&chunk.bytes[..chunk.used], b"x");
                            output.recycle(chunk);
                        }
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(budget.diagnostics().output_bytes, 0);
    }

    #[test]
    fn aggregate_capacity_keeps_input_and_output_readiness_independent() {
        let budget = TransportBudget::new(TransportLimits {
            input_bytes: Some(1),
            output_bytes: Some(1),
            ..Default::default()
        });
        let output = Output::new().unwrap();
        output.set_budget(budget.clone()).unwrap();
        let (input, mut consumer) = super::super::input::channel().unwrap();
        input.set_budget(budget.clone()).unwrap();
        let (sender, wakes) = std::sync::mpsc::channel();
        input.set_waker(Arc::new(move || {
            let _ = sender.send(());
        }));
        output.drain_notification().unwrap();

        input.submit(b"a").unwrap();
        let bytes = consumer.next_chunk().unwrap().unwrap();
        consumer.delivered(bytes.len());
        assert!(wakes.try_recv().is_ok());
        while wakes.try_recv().is_ok() {}
        // Freeing input admission must not wake an unrelated output reader.
        assert_eq!(
            poll(
                &mut [PollFd::new(output.as_fd(), PollFlags::POLLIN)],
                PollTimeout::ZERO,
            )
            .unwrap(),
            0
        );
        assert_eq!(output.read(&mut &b"x"[..]).unwrap(), Some(1));
        assert!(!output.can_read());
        output.take().unwrap();
        assert!(output.can_read());
        // Draining output must not schedule otherwise idle input consumers.
        assert!(wakes.try_recv().is_err());
        output.drain_notification().unwrap();

        // Reconfiguring shared ceilings still wakes both independent owners.
        budget.set_limits(TransportLimits::default());
        assert!(wakes.try_recv().is_ok());
        assert_eq!(
            poll(
                &mut [PollFd::new(output.as_fd(), PollFlags::POLLIN)],
                PollTimeout::ZERO,
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn lowered_output_admission_keeps_bytes_and_zero_limit_waits_for_a_wake() {
        let output = Output::new().unwrap();
        output.read(&mut &b"abc"[..]).unwrap();
        output.set_transport_limits(TransportLimits {
            output_bytes: Some(0),
            ..Default::default()
        });
        assert!(!output.can_read());
        assert_eq!(output.received_bytes(), 3);
        assert_eq!(output.applied_bytes(), 0);
        let chunk = output.take().unwrap();
        assert_eq!(&chunk.bytes[..chunk.used], b"abc");
        assert_eq!(output.applied_bytes(), 0);
        output.applied(chunk.used);
        assert_eq!(output.applied_bytes(), 3);
        output.drain_notification().unwrap();
        output.set_transport_limits(TransportLimits {
            output_bytes: Some(2),
            ..Default::default()
        });
        assert!(output.can_read());
        assert_eq!(
            poll(
                &mut [PollFd::new(output.as_fd(), PollFlags::POLLIN)],
                PollTimeout::ZERO
            )
            .unwrap(),
            1
        );
        assert_eq!(output.read(&mut &b"xyz"[..]).unwrap(), Some(2));
    }
}
