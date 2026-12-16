//! A pollable wake for PTY input, output capacity and shutdown on Linux and macOS.
//! The queue or shutdown flag owns the state; a wake only requests a recheck.
#[cfg(target_os = "linux")]
use nix::{
    errno::Errno,
    sys::eventfd::{EfdFlags, EventFd},
};
use std::{
    io,
    os::fd::{AsFd, BorrowedFd},
};
#[cfg(not(target_os = "linux"))]
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
};

pub(super) struct Notification {
    #[cfg(target_os = "linux")]
    event: EventFd,
    #[cfg(not(target_os = "linux"))]
    receiver: UnixStream,
    #[cfg(not(target_os = "linux"))]
    sender: UnixStream,
}

impl Notification {
    pub(super) fn new() -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            Ok(Self {
                event: EventFd::from_value_and_flags(
                    0,
                    EfdFlags::EFD_CLOEXEC | EfdFlags::EFD_NONBLOCK,
                )?,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let (receiver, sender) = UnixStream::pair()?;
            receiver.set_nonblocking(true)?;
            sender.set_nonblocking(true)?;
            Ok(Self { receiver, sender })
        }
    }

    pub(super) fn notify(&self) {
        let _ = self.try_notify();
    }

    pub(super) fn try_notify(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            // Saturation means a wake is already pending. Retry only EINTR.
            loop {
                match self.event.write(1) {
                    Ok(_) | Err(Errno::EAGAIN) => return Ok(()),
                    Err(Errno::EINTR) => continue,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        // UnixStream suppresses SIGPIPE. A full socket already has a wake pending.
        match (&self.sender).write_all(&[1]) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            result => result,
        }
    }

    pub(super) fn drain(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            // A read clears the coalesced counter. Stop after that snapshot:
            // concurrent producers must not keep the reactor draining forever.
            loop {
                match self.event.read() {
                    Ok(_) | Err(Errno::EAGAIN) => return Ok(()),
                    Err(Errno::EINTR) => continue,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut bytes = [0; 256];
            loop {
                match (&self.receiver).read(&mut bytes) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "PTY notification closed",
                        ));
                    }
                    Ok(_) => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
        }
    }
}

impl AsFd for Notification {
    fn as_fd(&self) -> BorrowedFd<'_> {
        #[cfg(target_os = "linux")]
        {
            self.event.as_fd()
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.receiver.as_fd()
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

    #[test]
    fn saturated_wake_coalesces_and_rearms_after_drain() {
        let wake = Notification::new().unwrap();
        let ready = || {
            poll(
                &mut [PollFd::new(wake.as_fd(), PollFlags::POLLIN)],
                PollTimeout::ZERO,
            )
            .unwrap()
        };
        assert_eq!(ready(), 0);
        wake.event.write(u64::MAX - 1).unwrap();
        wake.try_notify().unwrap();
        assert_eq!(ready(), 1);
        wake.drain().unwrap();
        assert_eq!(ready(), 0);
        // Empty drains do not block, and the next submission must wake again.
        wake.drain().unwrap();
        wake.try_notify().unwrap();
        assert_eq!(ready(), 1);
        wake.drain().unwrap();
        assert_eq!(ready(), 0);
    }
}
