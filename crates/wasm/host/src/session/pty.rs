//! Host input policy for the engine's shared native PTY process.
use super::{InputOutcome, PendingWrite};
use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::atomic::Ordering,
};

pub(super) fn write_pending(
    writes: &mut VecDeque<PendingWrite>,
    master: &mut impl Write,
) -> io::Result<()> {
    while let Some(write) = writes.front_mut() {
        if write
            .authorized
            .as_ref()
            .is_some_and(|lease| !lease.load(Ordering::Acquire))
        {
            let mut write = writes.pop_front().unwrap();
            if let Some(reply) = write.reply.take() {
                let _ = reply.send(Ok(if write.offset == 0 {
                    InputOutcome::Rejected
                } else {
                    InputOutcome::Interrupted
                }));
            }
            continue;
        }
        if write.offset == write.bytes.len() {
            let mut write = writes.pop_front().unwrap();
            if let Some(reply) = write.reply.take() {
                let _ = reply.send(Ok(InputOutcome::Written));
            }
            continue;
        }
        // Recheck directly before every OS write, including retries and partial writes.
        match master.write(&write.bytes[write.offset..]) {
            Ok(0) => {
                close_input(writes);
                return Ok(());
            }
            Ok(count) => write.offset += count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if error.raw_os_error() == Some(libc::EIO)
                    || error.kind() == io::ErrorKind::BrokenPipe =>
            {
                close_input(writes);
                return Ok(());
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn close_input(writes: &mut VecDeque<PendingWrite>) {
    for mut write in writes.drain(..) {
        if let Some(reply) = write.reply.take() {
            let _ = reply.send(Ok(if write.offset == 0 {
                InputOutcome::Rejected
            } else {
                InputOutcome::Interrupted
            }));
        }
    }
}
