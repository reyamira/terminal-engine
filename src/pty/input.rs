use super::Notification;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::{Deref, DerefMut},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::fs::FileExt,
    },
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

// Working chunk size, not a payload limit. Backlog lives in an unlinked file.
const CHUNK_BYTES: usize = 64 * 1024;

struct Queue {
    spool: File,
    read_offset: u64,
    write_offset: u64,
}

impl Queue {
    fn reclaim_consumed(&mut self) -> io::Result<()> {
        let unread = self.write_offset - self.read_offset;
        // Each compaction copies no more than the bytes consumed since the
        // previous compaction. Keep small prefixes to amortize filesystem work.
        if self.read_offset < unread || self.read_offset < CHUNK_BYTES as u64 {
            return Ok(());
        }
        let mut buffer = [0; CHUNK_BYTES];
        let mut copied = 0;
        while copied < unread {
            let count = (unread - copied).min(CHUNK_BYTES as u64) as usize;
            self.spool
                .read_exact_at(&mut buffer[..count], self.read_offset + copied)?;
            self.spool.write_all_at(&buffer[..count], copied)?;
            copied += count as u64;
        }
        // Source and destination do not overlap: unread <= read_offset.
        // Publish rebased offsets only after the complete copy and truncate.
        self.spool.set_len(unread)?;
        self.read_offset = 0;
        self.write_offset = unread;
        Ok(())
    }
}

struct Shared {
    queue: Mutex<Queue>,
    error: Mutex<Option<crate::Error>>,
    closed: AtomicBool,
    waiting: AtomicBool,
    wake: Notification,
}

// Unlock before waking a consumer that could not acquire the spool. This also
// covers failed submissions and prevents lost wakes during a streamed append.
struct QueueGuard<'a> {
    queue: Option<MutexGuard<'a, Queue>>,
    shared: &'a Shared,
}

impl Deref for QueueGuard<'_> {
    type Target = Queue;
    fn deref(&self) -> &Queue {
        self.queue.as_ref().unwrap()
    }
}

impl DerefMut for QueueGuard<'_> {
    fn deref_mut(&mut self) -> &mut Queue {
        self.queue.as_mut().unwrap()
    }
}

impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        if self.shared.closed.load(Ordering::Acquire) {
            let _ = self.queue.as_mut().unwrap().spool.set_len(0);
        }
        drop(self.queue.take());
        if self.shared.waiting.swap(false, Ordering::AcqRel) {
            self.shared.wake.notify();
        }
    }
}

impl Shared {
    fn lock(&self) -> io::Result<QueueGuard<'_>> {
        let queue = self
            .queue
            .lock()
            .map_err(|_| io::Error::other("PTY is closed"))?;
        Ok(QueueGuard {
            queue: Some(queue),
            shared: self,
        })
    }

    #[cfg(feature = "shared-io")]
    fn try_lock(&self) -> io::Result<QueueGuard<'_>> {
        self.waiting.store(true, Ordering::Release);
        match self.queue.try_lock() {
            Ok(queue) => {
                self.waiting.store(false, Ordering::Release);
                Ok(QueueGuard {
                    queue: Some(queue),
                    shared: self,
                })
            }
            Err(std::sync::TryLockError::WouldBlock) => Err(io::ErrorKind::WouldBlock.into()),
            Err(std::sync::TryLockError::Poisoned(_)) => Err(io::Error::other("PTY is closed")),
        }
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            // A streaming producer owns its guard until it returns. Its guard
            // truncates the spool later; closure itself never waits for it.
            if let Ok(queue) = self.queue.try_lock() {
                let _ = queue.spool.set_len(0);
            }
            self.wake.notify();
        }
    }
}

#[derive(Clone)]
pub struct Input {
    shared: Arc<Shared>,
}

impl Input {
    pub fn submit(&self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.append(|spool| {
            spool.write_all(bytes)?;
            Ok(bytes.len() as u64)
        })
    }

    pub fn submit_reader(&self, reader: &mut impl Read) -> io::Result<()> {
        self.append(|spool| io::copy(reader, spool))
    }

    /// Keep each submission atomic. The consumer cannot see a prefix on a
    /// reader, filesystem or notification failure.
    fn append(&self, write: impl FnOnce(&mut File) -> io::Result<u64>) -> io::Result<()> {
        let mut queue = self.shared.lock()?;
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY is closed"));
        }
        // Compaction belongs to the submitting thread, not a shared I/O turn.
        queue.reclaim_consumed()?;
        let start = queue.write_offset;
        queue.spool.seek(SeekFrom::Start(start))?;
        let result = write(&mut queue.spool).and_then(|count| {
            if self.shared.closed.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY is closed"));
            }
            let end = start
                .checked_add(count)
                .ok_or_else(|| io::Error::other("PTY input offset overflow"))?;
            // Wake only on empty-to-readable transitions. The consumer checks
            // the offsets under this same lock before blocking on the descriptor.
            if count != 0 && start == queue.read_offset {
                self.shared.wake.try_notify()?;
            }
            queue.write_offset = end;
            Ok(())
        });
        if result.is_err() {
            queue.spool.set_len(start)?;
        }
        result
    }

    pub(super) fn check_error(&self) -> crate::Result<()> {
        let error = self
            .shared
            .error
            .lock()
            .map_err(|_| "PTY input error lock failed")?;
        match &*error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    pub(super) fn close(&self) {
        self.shared.close();
    }
}

pub(crate) struct Consumer {
    shared: Arc<Shared>,
    spare: Option<Vec<u8>>,
}

impl Consumer {
    pub(super) fn fail(&mut self, error: io::Error) {
        *self
            .shared
            .error
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(error.into());
        self.shared.close();
    }

    pub(crate) fn next_chunk(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        #[cfg(feature = "shared-io")]
        let mut queue = self.shared.try_lock()?;
        #[cfg(not(feature = "shared-io"))]
        let mut queue = self.shared.lock()?;
        if self.shared.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let available = queue.write_offset - queue.read_offset;
        if available == 0 {
            return Ok(None);
        }
        let count = available.min(CHUNK_BYTES as u64) as usize;
        let mut chunk = self.spare.take().unwrap_or_default();
        chunk.try_reserve_exact(count).map_err(io::Error::other)?;
        chunk.resize(count, 0);
        queue.spool.read_exact_at(&mut chunk, queue.read_offset)?;
        let consumed = queue.read_offset + count as u64;
        if consumed == queue.write_offset {
            // Keep offsets unchanged until truncation succeeds.
            queue.spool.set_len(0)?;
            queue.read_offset = 0;
            queue.write_offset = 0;
        } else {
            queue.read_offset = consumed;
        }
        Ok(Some(chunk))
    }

    pub(super) fn recycle(&mut self, mut chunk: Vec<u8>) {
        chunk.clear();
        self.spare = Some(chunk);
    }

    pub(super) fn drain_notification(&self) -> io::Result<()> {
        self.shared.wake.drain()
    }
}

impl AsFd for Consumer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.shared.wake.as_fd()
    }
}

impl Drop for Consumer {
    fn drop(&mut self) {
        self.shared.close();
    }
}

pub(crate) fn channel() -> io::Result<(Input, Consumer)> {
    let spool = crate::session::temporary_file()?;
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue {
            spool,
            read_offset: 0,
            write_offset: 0,
        }),
        error: Mutex::new(None),
        closed: AtomicBool::new(false),
        waiting: AtomicBool::new(false),
        wake: Notification::new()?,
    });
    Ok((
        Input {
            shared: shared.clone(),
        },
        Consumer {
            shared,
            spare: None,
        },
    ))
}

#[cfg(test)]
mod tests {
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
        // End the first chunk in the middle of a streamed submission. The
        // remaining tail must survive a subsequent append.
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
        {
            let mut ready = [PollFd::new(consumer.as_fd(), PollFlags::POLLIN)];
            assert_eq!(poll(&mut ready, PollTimeout::ZERO).unwrap(), 0);
        }
        input.submit(b"third").unwrap();
        {
            let mut ready = [PollFd::new(consumer.as_fd(), PollFlags::POLLIN)];
            assert_eq!(poll(&mut ready, PollTimeout::ZERO).unwrap(), 1);
        }
        consumer.drain_notification().unwrap();
        assert_eq!(consumer.next_chunk().unwrap().unwrap(), b"third");
    }
}
