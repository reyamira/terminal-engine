//! The scan-based poll control for integrated and shared process groups.
use super::{COMMAND_LIMIT, Node, Notification, Ready};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use std::{
    os::fd::AsFd,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::Instant,
};

#[derive(Clone, Copy)]
enum Source {
    Commands,
    Shutdown(usize),
    Exit(usize),
    Input(usize),
    Capacity(usize),
    Master(usize),
}

#[derive(Default)]
struct Poller {
    sources: Vec<Source>,
    ready: Vec<Ready>,
}

impl Poller {
    fn wait(
        &mut self,
        nodes: &[Node],
        wake: Option<&Notification>,
        commands_pending: bool,
    ) -> Result<(), Errno> {
        self.sources.clear();
        self.ready.clear();
        self.ready.resize(nodes.len(), Ready::default());
        // These borrows end before a turn can close or remove any owner.
        let mut fds = Vec::with_capacity(nodes.len() * 5 + usize::from(wake.is_some()));
        if let Some(wake) = wake {
            fds.push(PollFd::new(wake.as_fd(), PollFlags::POLLIN));
            self.sources.push(Source::Commands);
        }
        let mut deadline = None;
        for (index, node) in nodes.iter().enumerate() {
            if !node.shutting_down {
                fds.push(PollFd::new(node.process.shutdown_fd(), PollFlags::POLLIN));
                self.sources.push(Source::Shutdown(index));
            }
            if !node.reaped {
                if let Some(fd) = node.process.monitor_fd() {
                    fds.push(PollFd::new(fd, PollFlags::POLLIN));
                    self.sources.push(Source::Exit(index));
                }
                if let Some(at) = node.process.deadline() {
                    deadline = Some(deadline.map_or(at, |current: Instant| current.min(at)));
                }
            }
            if let Some(io) = &node.io {
                let [input, capacity, master] = io.descriptors();
                fds.push(PollFd::new(input, PollFlags::POLLIN));
                self.sources.push(Source::Input(index));
                fds.push(PollFd::new(capacity, PollFlags::POLLIN));
                self.sources.push(Source::Capacity(index));
                let interest = io.interest();
                // Capacity, exit and shutdown remain active when output is full.
                if !interest.is_empty() {
                    fds.push(PollFd::new(master, interest));
                    self.sources.push(Source::Master(index));
                }
            }
        }
        let timeout = if commands_pending {
            PollTimeout::ZERO
        } else if let Some(at) = deadline {
            let millis = at
                .saturating_duration_since(Instant::now())
                .as_nanos()
                .div_ceil(1_000_000)
                .min(i32::MAX as u128);
            PollTimeout::try_from(millis as i32).unwrap()
        } else {
            PollTimeout::NONE
        };
        poll(&mut fds, timeout)?;
        let failure = PollFlags::POLLERR | PollFlags::POLLHUP | PollFlags::POLLNVAL;
        for (fd, source) in fds.iter().zip(&self.sources) {
            let events = fd.revents().unwrap_or(PollFlags::POLLNVAL);
            if events.is_empty() {
                continue;
            }
            match *source {
                Source::Commands => {
                    if let Some(wake) = wake {
                        // Drain fully: a bounded command batch uses a zero timeout
                        // until its remaining commands have been consumed.
                        if wake.drain().is_err() || events.intersects(failure) {
                            return Err(Errno::EIO);
                        }
                    }
                }
                Source::Shutdown(index) => self.ready[index].shutdown = true,
                Source::Exit(index) => self.ready[index].exited = true,
                Source::Input(index) => {
                    self.ready[index].io.input = true;
                    self.ready[index].io.failed |= events.intersects(failure);
                }
                Source::Capacity(index) => {
                    self.ready[index].io.capacity = true;
                    self.ready[index].io.failed |= events.intersects(failure);
                }
                Source::Master(index) => self.ready[index].io.master |= events,
            }
        }
        Ok(())
    }
}

pub(super) fn run(mut nodes: Vec<Node>, control: Option<(Receiver<Node>, Arc<Notification>)>) {
    let mut poller = Poller::default();
    loop {
        let mut commands_pending = false;
        if let Some((commands, _)) = &control {
            for count in 0..COMMAND_LIMIT {
                match commands.try_recv() {
                    Ok(node) => nodes.push(node),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
                commands_pending = count + 1 == COMMAND_LIMIT;
            }
        }
        for node in &mut nodes {
            if node.fresh {
                drop(node.turn(Ready::default()));
            }
        }
        nodes.retain(|node| !node.finished());
        if nodes.is_empty() && control.is_none() {
            return;
        }
        match poller.wait(
            &nodes,
            control.as_ref().map(|(_, wake)| wake.as_ref()),
            commands_pending,
        ) {
            Ok(()) => {}
            Err(Errno::EINTR) => continue,
            // Dropping Process rolls back and reaps every remaining child.
            Err(_) => return,
        }
        for (node, ready) in nodes.iter_mut().zip(&poller.ready) {
            drop(node.turn(*ready));
        }
        nodes.retain(|node| !node.finished());
    }
}
