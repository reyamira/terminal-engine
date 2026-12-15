use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
    sync::{Arc, Mutex},
};

// Working chunk size, not a payload limit. Backlog lives in an unlinked file.
const CHUNK_BYTES: usize = 64 * 1024;

struct Queue {
    spool: File,
    read_offset: u64,
    write_offset: u64,
    closed: bool,
    error: Option<String>,
}

impl Queue {
    fn reclaim_consumed(&mut self) -> io::Result<()> {
        let unread = self.write_offset - self.read_offset;
        if unread == 0 {
            if self.read_offset != 0 {
                self.spool.set_len(0)?;
            }
            self.read_offset = 0;
            self.write_offset = 0;
            return Ok(());
        }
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
                .seek(SeekFrom::Start(self.read_offset + copied))?;
            self.spool.read_exact(&mut buffer[..count])?;
            self.spool.seek(SeekFrom::Start(copied))?;
            self.spool.write_all(&buffer[..count])?;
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
    wake: super::output::Notification,
}

impl Shared {
    fn notify(&self) -> io::Result<()> {
        self.wake.try_notify()
    }

    fn close(&self) {
        let mut queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
        queue.closed = true;
        let _ = queue.spool.set_len(0);
        let _ = self.notify();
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
        let mut queue = self
            .shared
            .queue
            .lock()
            .map_err(|_| io::Error::other("PTY is closed"))?;
        if queue.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY is closed"));
        }
        let end = queue
            .write_offset
            .checked_add(u64::try_from(bytes.len()).map_err(io::Error::other)?)
            .ok_or_else(|| io::Error::other("PTY input offset overflow"))?;
        self.append(&mut queue, end, |spool| spool.write_all(bytes))
    }

    pub fn submit_reader(&self, reader: &mut impl Read) -> io::Result<()> {
        let mut queue = self
            .shared
            .queue
            .lock()
            .map_err(|_| io::Error::other("PTY is closed"))?;
        if queue.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY is closed"));
        }
        let start = queue.write_offset;
        queue.spool.seek(SeekFrom::Start(start))?;
        let mut buffer = [0; CHUNK_BYTES];
        let mut end = start;
        let result = (|| {
            loop {
                let count = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                };
                end = end
                    .checked_add(count as u64)
                    .ok_or_else(|| io::Error::other("PTY input offset overflow"))?;
                queue.spool.write_all(&buffer[..count])?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            queue.spool.set_len(start)?;
            return Err(error);
        }
        queue.write_offset = end;
        self.shared.notify()
    }

    fn append(
        &self,
        queue: &mut Queue,
        end: u64,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        let start = queue.write_offset;
        queue.spool.seek(SeekFrom::Start(start))?;
        // Filesystem backpressure never waits for owner-thread output draining.
        // The queue lock keeps entire submissions in order.
        if let Err(error) = write(&mut queue.spool) {
            queue.spool.set_len(start)?;
            return Err(error);
        }
        queue.write_offset = end;
        self.shared.notify()
    }

    pub(super) fn check_error(&self) -> Result<(), String> {
        let queue = self
            .shared
            .queue
            .lock()
            .map_err(|_| "PTY input queue lock failed")?;
        match &queue.error {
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
        let mut queue = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        queue.error = Some(error.to_string());
        queue.closed = true;
    }

    pub(crate) fn next_chunk(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut queue = self
            .shared
            .queue
            .lock()
            .map_err(|_| io::Error::other("PTY is closed"))?;
        if queue.closed {
            return Ok(None);
        }
        queue.reclaim_consumed()?;
        let available = queue.write_offset - queue.read_offset;
        if available == 0 {
            return Ok(None);
        }
        let count = available.min(CHUNK_BYTES as u64) as usize;
        let mut chunk = self.spare.take().unwrap_or_default();
        chunk.try_reserve_exact(count).map_err(io::Error::other)?;
        chunk.resize(count, 0);
        let start = queue.read_offset;
        queue.spool.seek(SeekFrom::Start(start))?;
        queue.spool.read_exact(&mut chunk)?;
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

impl AsRawFd for Consumer {
    fn as_raw_fd(&self) -> RawFd {
        self.shared.wake.as_raw_fd()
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
            closed: false,
            error: None,
        }),
        wake: super::output::Notification::new()?,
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
