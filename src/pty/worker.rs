use super::{input, output};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use std::{
    fs::File,
    io::{self, Write},
    os::fd::AsFd,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) fn io_loop(
    mut master: File,
    mut writes: input::Consumer,
    reads: output::Output,
    stop: Arc<AtomicBool>,
) {
    let mut pending_write: Option<Vec<u8>> = None;
    let mut write_offset = 0;
    while !stop.load(Ordering::Acquire) {
        if pending_write.is_none() {
            match writes.next_chunk() {
                Ok(Some(bytes)) => {
                    pending_write = Some(bytes);
                    write_offset = 0;
                }
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => {
                    writes.fail(error);
                    break;
                }
            }
        }
        let events = if reads.can_read() {
            PollFlags::POLLIN
        } else {
            PollFlags::empty()
        } | if pending_write.is_some() {
            PollFlags::POLLOUT
        } else {
            PollFlags::empty()
        };
        let ready = {
            let mut fds = [
                PollFd::new(writes.as_fd(), PollFlags::POLLIN),
                PollFd::new(reads.as_fd(), PollFlags::POLLIN),
                PollFd::new(master.as_fd(), events),
            ];
            // Exclude a full read-only PTY, otherwise POLLHUP can spin while
            // queued output waits for the owner to return capacity.
            let count = if events.is_empty() { 2 } else { 3 };
            match poll(&mut fds[..count], PollTimeout::NONE) {
                Ok(_) => {}
                Err(Errno::EINTR) => continue,
                Err(error) => {
                    writes.fail(error.into());
                    break;
                }
            }
            [fds[0].revents(), fds[1].revents(), fds[2].revents()]
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        let failures = PollFlags::POLLERR | PollFlags::POLLHUP | PollFlags::POLLNVAL;
        if ready[0].is_none_or(|events| events.intersects(failures))
            || ready[1].is_none_or(|events| events.intersects(failures))
        {
            writes.fail(io::Error::other("PTY notification descriptor failed"));
            break;
        }
        if ready[0].is_some_and(|events| events.contains(PollFlags::POLLIN)) {
            if let Err(error) = writes.drain_notification() {
                writes.fail(error);
                break;
            }
        }
        if ready[1].is_some_and(|events| events.contains(PollFlags::POLLIN)) {
            if let Err(error) = reads.drain_notification() {
                writes.fail(error);
                break;
            }
        }
        let Some(master_events) = ready[2] else {
            writes.fail(io::Error::other("PTY descriptor reported unknown events"));
            break;
        };
        if master_events.contains(PollFlags::POLLNVAL) {
            writes.fail(io::Error::other("PTY descriptor is invalid"));
            break;
        }
        if master_events.contains(PollFlags::POLLOUT) {
            if let Some(bytes) = pending_write.as_ref() {
                match master.write(&bytes[write_offset..]) {
                    Ok(0) => {
                        writes.fail(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "PTY write returned zero",
                        ));
                        break;
                    }
                    Ok(count) => {
                        reads.delivered(count);
                        write_offset += count;
                        if write_offset == bytes.len() {
                            writes.recycle(pending_write.take().unwrap());
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                        pending_write = None;
                    }
                    Err(error) => {
                        writes.fail(error);
                        break;
                    }
                }
            }
        }
        let mut eof = false;
        if master_events.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR) {
            match reads.read(&mut master) {
                Ok(Some(0)) => eof = true,
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    if error.raw_os_error() != Some(libc::EIO) {
                        writes.fail(error);
                    }
                    eof = true;
                }
            }
        }
        if eof {
            break;
        }
    }
    // Publish input closure before the output-finished callback can run.
    drop(writes);
    reads.finish();
}
