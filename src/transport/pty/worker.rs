use super::{
    input,
    io::{Ready, State},
    output,
};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use std::{
    fs::File,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) fn io_loop(
    master: Arc<File>,
    writes: input::Consumer,
    reads: output::Output,
    stop: Arc<AtomicBool>,
) {
    let mut state = State::new(master, writes, reads);
    let mut ready = Ready::default();
    while !stop.load(Ordering::Acquire) {
        if !state.turn(ready) || stop.load(Ordering::Acquire) {
            break;
        }
        let interest = state.interest();
        let polled = {
            let [input, capacity, master] = state.descriptors();
            let mut fds = [
                PollFd::new(input, PollFlags::POLLIN),
                PollFd::new(capacity, PollFlags::POLLIN),
                PollFd::new(master, interest),
            ];
            // A full read-only PTY can report POLLHUP without capacity.
            let count = if interest.is_empty() { 2 } else { 3 };
            match poll(&mut fds[..count], PollTimeout::NONE) {
                Ok(_) => {
                    let [input, capacity, master] =
                        fds.map(|fd| fd.revents().unwrap_or(PollFlags::POLLNVAL));
                    let failures = PollFlags::POLLERR | PollFlags::POLLHUP | PollFlags::POLLNVAL;
                    Ok(Ready {
                        input: input.contains(PollFlags::POLLIN),
                        capacity: capacity.contains(PollFlags::POLLIN),
                        master,
                        failed: (input | capacity).intersects(failures),
                    })
                }
                Err(Errno::EINTR) => {
                    ready = Ready::default();
                    continue;
                }
                Err(error) => Err(io::Error::from(error)),
            }
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        ready = match polled {
            Ok(ready) => ready,
            Err(error) => {
                state.fail(error);
                break;
            }
        };
    }
}
