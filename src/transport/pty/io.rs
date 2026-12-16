use super::{input, output};
use nix::poll::PollFlags;
use std::{
    fs::File,
    io::{self, Write},
    os::fd::{AsFd, BorrowedFd},
    sync::Arc,
};

#[derive(Clone, Copy)]
pub(super) struct Ready {
    pub(super) input: bool,
    pub(super) capacity: bool,
    pub(super) master: PollFlags,
    pub(super) failed: bool,
}

impl Default for Ready {
    fn default() -> Self {
        Self {
            input: false,
            capacity: false,
            master: PollFlags::empty(),
            failed: false,
        }
    }
}

#[cfg(feature = "shared-io")]
impl Ready {
    pub(super) fn any(self) -> bool {
        self.input || self.capacity || !self.master.is_empty() || self.failed
    }
}

pub(super) struct State {
    master: Arc<File>,
    writes: input::Consumer,
    reads: output::Output,
    pending: Option<Vec<u8>>,
    offset: usize,
    input_ready: bool,
}

impl State {
    pub(super) fn new(master: Arc<File>, writes: input::Consumer, reads: output::Output) -> Self {
        Self {
            master,
            writes,
            reads,
            pending: None,
            offset: 0,
            input_ready: true,
        }
    }

    pub(super) fn descriptors(&self) -> [BorrowedFd<'_>; 3] {
        [self.writes.as_fd(), self.reads.as_fd(), self.master.as_fd()]
    }

    pub(super) fn interest(&self) -> PollFlags {
        let read = if self.reads.can_read() {
            PollFlags::POLLIN
        } else {
            PollFlags::empty()
        };
        let write = if self.pending.is_some() {
            PollFlags::POLLOUT
        } else {
            PollFlags::empty()
        };
        read | write
    }

    pub(super) fn turn(&mut self, ready: Ready) -> bool {
        match self.service(ready) {
            Ok(active) => active,
            Err(error) => {
                self.fail(error);
                false
            }
        }
    }

    pub(super) fn fail(&mut self, error: io::Error) {
        self.writes.fail(error);
    }

    fn service(&mut self, ready: Ready) -> io::Result<bool> {
        if ready.failed {
            return Err(io::Error::other("PTY notification descriptor failed"));
        }
        if ready.input {
            self.input_ready = true;
            self.writes.drain_notification()?;
        }
        if ready.capacity {
            self.reads.drain_notification()?;
        }
        if ready.master.contains(PollFlags::POLLNVAL) {
            return Err(io::Error::other("PTY descriptor is invalid"));
        }
        // One write and one spool chunk per turn.
        if ready
            .master
            .intersects(PollFlags::POLLOUT | PollFlags::POLLHUP | PollFlags::POLLERR)
        {
            if let Some(bytes) = &self.pending {
                match self.master.as_ref().write(&bytes[self.offset..]) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "PTY write returned zero",
                        ));
                    }
                    Ok(count) => {
                        self.writes.delivered(count);
                        self.reads.delivered(count);
                        self.offset += count;
                        if self.offset == bytes.len() {
                            self.writes.recycle(self.pending.take().unwrap());
                        }
                    }
                    Err(error) if retryable(&error) => {}
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                        // Input closure does not discard unread output.
                        self.pending = None;
                        // Retain the notification descriptor for shutdown wakes.
                        self.writes.close();
                        self.input_ready = false;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if ready
            .master
            .intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
        {
            // Amortize readiness and rearming across a burst without letting
            // a continuously readable PTY monopolize its shard.
            for _ in 0..4 {
                match self.reads.read(&mut self.master.as_ref()) {
                    Ok(Some(0)) => return Ok(false),
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(error) if retryable(&error) => break,
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => return Ok(false),
                    Err(error) => return Err(error),
                }
            }
        }
        if self.input_ready && self.pending.is_none() {
            match self.writes.next_chunk() {
                Ok(bytes) => {
                    self.input_ready = bytes.is_some();
                    self.pending = bytes;
                    self.offset = 0;
                }
                // The input queue wakes us after releasing its spool lock.
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.input_ready = false;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // Publish input closure before calling an owner's output callback.
        self.writes.close();
        self.reads.finish();
    }
}

fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}
