//! A pollable wake for PTY input, output capacity and shutdown on Linux and macOS.
//! The queue or shutdown flag owns the state; a wake only requests a recheck.
use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
};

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
        // UnixStream suppresses SIGPIPE. A full socket already has a wake pending.
        match (&self.sender).write_all(&[1]) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            result => result,
        }
    }

    pub(super) fn drain(&self) -> io::Result<()> {
        let mut bytes = [0; 256];
        loop {
            match (&self.receiver).read(&mut bytes) {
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

impl AsFd for Notification {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.receiver.as_fd()
    }
}
