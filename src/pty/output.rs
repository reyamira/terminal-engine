use std::{
    collections::VecDeque,
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
        unix::net::UnixStream,
    },
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

// A working buffer size, not an output or queue limit.
const CHUNK_BYTES: usize = 64 * 1024;
type Waker = Arc<dyn Fn() + Send + Sync>;

pub(super) struct Notification {
    receiver: UnixStream,
    sender: UnixStream,
}

impl Notification {
    pub(super) fn new() -> io::Result<Self> {
        let (receiver, sender) = UnixStream::pair()?;
        receiver.set_nonblocking(true)?;
        sender.set_nonblocking(true)?;
        Ok(Self { receiver, sender })
    }

    pub(super) fn notify(&self) {
        let _ = self.try_notify();
    }

    pub(super) fn try_notify(&self) -> io::Result<()> {
        let mut sender = &self.sender;
        loop {
            // UnixStream suppresses SIGPIPE. A full socket already has a wake pending.
            match std::io::Write::write(&mut sender, &[1]) {
                Ok(1) => return Ok(()),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "PTY notification write returned zero",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) fn drain(&self) -> io::Result<()> {
        let mut receiver = &self.receiver;
        let mut bytes = [0; 256];
        loop {
            match receiver.read(&mut bytes) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "PTY notification closed",
                    ));
                }
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl AsRawFd for Notification {
    fn as_raw_fd(&self) -> RawFd {
        self.receiver.as_raw_fd()
    }
}

impl AsFd for Notification {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.receiver.as_fd()
    }
}

struct Chunk {
    bytes: Vec<u8>,
    used: usize,
}

struct Queue {
    ready: VecDeque<Chunk>,
    spare: Vec<Vec<u8>>,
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
}

impl Queue {
    fn update_pressure(&mut self) {
        let full = !self.closed && self.bytes >= self.target;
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
    capacity: Notification,
}

#[derive(Clone)]
pub(super) struct Output(Arc<Shared>);

impl Output {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self(Arc::new(Shared {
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
            }),
            capacity: Notification::new()?,
        })))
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

    pub(super) fn wake(&self) {
        let waker = {
            let mut queue = self.0.queue.lock().unwrap();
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
        let queue = self.0.queue.lock().unwrap();
        let allocated_buffer_bytes = queue
            .ready
            .iter()
            .fold(0usize, |sum, chunk| {
                sum.saturating_add(chunk.bytes.capacity())
            })
            .saturating_add(
                queue
                    .spare
                    .iter()
                    .fold(0usize, |sum, bytes| sum.saturating_add(bytes.capacity())),
            );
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

    pub(super) fn take(&self) -> Option<(Vec<u8>, usize)> {
        let mut queue = self.0.queue.lock().unwrap();
        let chunk = queue.ready.pop_front()?;
        let was_full = queue.bytes >= queue.target;
        queue.bytes -= chunk.used;
        queue.update_pressure();
        if queue.ready.is_empty() {
            queue.sealed = true;
        }
        if was_full && queue.bytes < queue.target {
            self.0.capacity.notify();
        }
        Some((chunk.bytes, chunk.used))
    }

    pub(super) fn recycle(&self, bytes: Vec<u8>) {
        let mut queue = self.0.queue.lock().unwrap();
        if queue.spare.len() <= queue.target / CHUNK_BYTES {
            queue.spare.push(bytes);
        }
    }
    pub(super) fn can_read(&self) -> bool {
        let queue = self.0.queue.lock().unwrap();
        !queue.closed && queue.bytes < queue.target
    }

    /// Read directly into the reusable queue tail. The descriptor must be
    /// nonblocking: the owner never waits behind a blocking OS read.
    pub(super) fn read(&self, reader: &mut impl Read) -> io::Result<Option<usize>> {
        let mut queue = self.0.queue.lock().unwrap();
        if queue.closed || queue.bytes >= queue.target {
            return Ok(None);
        }
        let allowed = queue.target - queue.bytes;
        let new = queue.sealed
            || queue
                .ready
                .back()
                .is_none_or(|chunk| chunk.used == chunk.bytes.len());
        if new {
            let bytes = queue.spare.pop().unwrap_or_else(|| vec![0; CHUNK_BYTES]);
            queue.ready.push_back(Chunk { bytes, used: 0 });
            queue.sealed = false;
        }
        let chunk = queue.ready.back_mut().unwrap();
        let end = chunk.bytes.len().min(chunk.used.saturating_add(allowed));
        let result = reader.read(&mut chunk.bytes[chunk.used..end]);
        let waker = match &result {
            Ok(count) if *count != 0 => {
                chunk.used += *count;
                let empty = queue.bytes == 0;
                queue.produced = queue.produced.saturating_add(*count);
                queue.bytes += *count;
                queue.received_bytes = queue.received_bytes.saturating_add(*count as u64);
                queue.update_pressure();
                empty.then(|| queue.waker.clone()).flatten()
            }
            _ => {
                if new {
                    let chunk = queue.ready.pop_back().unwrap();
                    queue.spare.push(chunk.bytes);
                    queue.sealed = true;
                }
                None
            }
        };
        drop(queue);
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

impl AsRawFd for Output {
    fn as_raw_fd(&self) -> RawFd {
        self.0.capacity.as_raw_fd()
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
        let (buffer, used) = output.take().unwrap();
        assert_eq!(&buffer[..used], b"abc");
        output.recycle(buffer);
        assert!(!output.stats().backpressured);
        assert_eq!(output.read(&mut input).unwrap(), Some(3));
        assert_eq!(output.stats().backpressure_events, 2);
        output.set_max_bytes(NonZeroUsize::new(8));
        assert!(!output.stats().backpressured);
        assert_eq!(output.stats().target_bytes, 8);
    }
}
