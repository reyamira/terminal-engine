use super::super::{input, output};
use nix::poll::PollFlags;
use std::{
    fs::File,
    io::{self, Write},
    os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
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

impl Ready {
    pub(super) fn any(self) -> bool {
        self.input || self.capacity || !self.master.is_empty() || self.failed
    }
}

pub(super) struct State {
    master: File,
    writes: Option<input::Consumer>,
    reads: output::Output,
    pending: Option<Vec<u8>>,
    offset: usize,
    input_ready: bool,
}

impl State {
    pub(super) fn new(master: File, writes: input::Consumer, reads: output::Output) -> Self {
        Self {
            master,
            writes: Some(writes),
            reads,
            pending: None,
            offset: 0,
            input_ready: true,
        }
    }

    pub(super) fn master_fd(&self) -> RawFd {
        self.master.as_raw_fd()
    }

    pub(super) fn input_fd(&self) -> Option<RawFd> {
        self.writes
            .as_ref()
            .map(|writes| writes.as_fd().as_raw_fd())
    }

    pub(super) fn capacity_fd(&self) -> RawFd {
        self.reads.as_fd().as_raw_fd()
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
                if let Some(writes) = &mut self.writes {
                    writes.fail(error);
                }
                false
            }
        }
    }

    fn service(&mut self, ready: Ready) -> io::Result<bool> {
        if ready.failed {
            return Err(io::Error::other("PTY notification descriptor failed"));
        }
        if ready.input {
            self.input_ready = true;
            if let Some(writes) = &self.writes {
                drain(writes.as_fd())?;
            }
        }
        if ready.capacity {
            drain(self.reads.as_fd())?;
        }
        if ready.master.contains(PollFlags::POLLNVAL) {
            return Err(io::Error::other("PTY descriptor is invalid"));
        }
        // One write, one read and one spool chunk bound each session's turn.
        if ready
            .master
            .intersects(PollFlags::POLLOUT | PollFlags::POLLHUP | PollFlags::POLLERR)
        {
            if let Some(bytes) = &self.pending {
                match self.master.write(&bytes[self.offset..]) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "PTY write returned zero",
                        ));
                    }
                    Ok(count) => {
                        self.reads.delivered(count);
                        self.offset += count;
                        if self.offset == bytes.len() {
                            if let Some(writes) = &mut self.writes {
                                writes.recycle(self.pending.take().unwrap());
                            }
                        }
                    }
                    Err(error) if retryable(&error) => {}
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                        // Input closure does not discard unread output.
                        self.pending = None;
                        self.writes = None;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if ready
            .master
            .intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
        {
            match self.reads.read(&mut self.master) {
                Ok(Some(0)) => return Ok(false),
                Ok(_) => {}
                Err(error) if retryable(&error) => {}
                Err(error) if error.raw_os_error() == Some(libc::EIO) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        if self.input_ready && self.pending.is_none() {
            if let Some(writes) = &mut self.writes {
                match writes.next_chunk() {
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
        }
        Ok(true)
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // Publish input closure before calling an owner's output callback.
        drop(self.writes.take());
        self.reads.finish();
    }
}

fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

pub(super) fn drain(fd: BorrowedFd<'_>) -> io::Result<()> {
    let mut bytes = [0_u8; 256];
    // Read only once: concurrent producers must not extend this reactor turn.
    match nix::unistd::read(fd, &mut bytes).map_err(io::Error::from) {
        Ok(0) => Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "PTY notification closed",
        )),
        Ok(_) => Ok(()),
        Err(error) if retryable(&error) => Ok(()),
        Err(error) => Err(error),
    }
}
