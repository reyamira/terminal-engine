//! Persistent kernel readiness, serviced directly on the owning shard.
use super::{COMMAND_LIMIT, Node, Ready};
use mio::{Events, Interest, Poll, Registry, Token, event::Event, unix::SourceFd};
use nix::poll::PollFlags;
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    io,
    os::fd::{AsRawFd, RawFd},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    time::Duration,
};
use web_time::Instant;

pub(super) const WAKE: Token = Token(0);
const SOURCES: usize = 5;
const SHUTDOWN: usize = 0;
const EXIT: usize = 1;
const INPUT: usize = 2;
const CAPACITY: usize = 3;
const MASTER: usize = 4;
const TURN_LIMIT: usize = 64;

struct Entry {
    node: Node,
    registered: [Option<RawFd>; SOURCES],
    ready: Ready,
    queued: bool,
    deadline: Option<Instant>,
}

impl Entry {
    fn new(node: Node) -> Self {
        Self {
            node,
            registered: [None; SOURCES],
            ready: Ready::default(),
            queued: true,
            deadline: None,
        }
    }

    fn source(
        &mut self,
        registry: &Registry,
        id: usize,
        source: usize,
        fd: Option<RawFd>,
        interest: Interest,
    ) -> io::Result<()> {
        if self.registered[source] == fd {
            return Ok(());
        }
        if let Some(old) = self.registered[source].take() {
            registry.deregister(&mut SourceFd(&old))?;
        }
        if let Some(fd) = fd {
            registry.register(&mut SourceFd(&fd), Token(id * SOURCES + source), interest)?;
            self.registered[source] = Some(fd);
        }
        Ok(())
    }

    fn disarm(&mut self, registry: &Registry, sources: std::ops::Range<usize>) -> io::Result<()> {
        let mut result = Ok(());
        for source in sources {
            if let Some(fd) = self.registered[source].take() {
                // Try every removal even if an earlier removal failed.
                result = result.and(registry.deregister(&mut SourceFd(&fd)));
            }
        }
        result
    }

    fn arm(&mut self, registry: &Registry, id: usize, rearm_master: bool) -> io::Result<()> {
        let shutdown =
            (!self.node.shutting_down).then(|| self.node.process.shutdown_fd().as_raw_fd());
        self.source(registry, id, SHUTDOWN, shutdown, Interest::READABLE)?;
        let exit = (!self.node.reaped)
            .then(|| self.node.process.monitor_fd().map(|fd| fd.as_raw_fd()))
            .flatten();
        self.source(registry, id, EXIT, exit, Interest::READABLE)?;
        if let Some(state) = &self.node.io {
            let [input, capacity, master] = state.descriptors().map(|fd| fd.as_raw_fd());
            let flags = state.interest();
            let interest = match (
                flags.contains(PollFlags::POLLIN),
                flags.contains(PollFlags::POLLOUT),
            ) {
                (true, true) => Some(Interest::READABLE | Interest::WRITABLE),
                (true, false) => Some(Interest::READABLE),
                (false, true) => Some(Interest::WRITABLE),
                (false, false) => None,
            };
            self.source(registry, id, INPUT, Some(input), Interest::READABLE)?;
            self.source(registry, id, CAPACITY, Some(capacity), Interest::READABLE)?;
            if let Some(interest) = interest {
                let registered = self.registered[MASTER] == Some(master);
                self.source(registry, id, MASTER, Some(master), interest)?;
                if registered && rearm_master {
                    // A bounded read/write need not exhaust readiness. Refresh
                    // kernel readiness even when the interest stays unchanged.
                    registry.reregister(
                        &mut SourceFd(&master),
                        Token(id * SOURCES + MASTER),
                        interest,
                    )?;
                }
            } else {
                self.source(registry, id, MASTER, None, Interest::READABLE)?;
            }
        }
        Ok(())
    }

    fn event(&mut self, source: usize, event: &Event) {
        match source {
            SHUTDOWN => self.ready.shutdown = true,
            EXIT => self.ready.exited = true,
            INPUT | CAPACITY => {
                if source == INPUT {
                    self.ready.io.input = true;
                } else {
                    self.ready.io.capacity = true;
                }
                self.ready.io.failed |=
                    event.is_error() || event.is_read_closed() || event.is_write_closed();
            }
            MASTER => {
                if event.is_readable() {
                    self.ready.io.master |= PollFlags::POLLIN;
                }
                if event.is_writable() {
                    self.ready.io.master |= PollFlags::POLLOUT;
                }
                if event.is_read_closed() || event.is_write_closed() {
                    self.ready.io.master |= PollFlags::POLLHUP;
                }
                if event.is_error() {
                    self.ready.io.master |= PollFlags::POLLERR;
                }
            }
            _ => unreachable!("decoded source index"),
        }
    }
}

struct Reactor {
    poll: Poll,
    events: Events,
    commands: Receiver<Node>,
    nodes: HashMap<usize, Entry>,
    ready: VecDeque<usize>,
    // One cancellable deadline per node; repeated I/O does not grow this queue.
    deadlines: BTreeSet<(Instant, usize)>,
    next_id: usize,
}

impl Reactor {
    fn run(&mut self) -> io::Result<()> {
        self.run_poll(Poll::poll)
    }

    fn run_poll(
        &mut self,
        mut poll: impl FnMut(&mut Poll, &mut Events, Option<Duration>) -> io::Result<()>,
    ) -> io::Result<()> {
        loop {
            let mut commands_pending = false;
            for count in 0..COMMAND_LIMIT {
                let node = match self.commands.try_recv() {
                    Ok(node) => node,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                };
                let id = self.next_id;
                self.nodes.insert(id, Entry::new(node));
                // Never reuse tokens: queued events can outlive a removed node.
                self.next_id = id
                    .checked_add(1)
                    .filter(|next| *next <= (usize::MAX - (SOURCES - 1)) / SOURCES)
                    .ok_or_else(|| io::Error::other("PTY readiness token space exhausted"))?;
                self.ready.push_back(id);
                commands_pending = count + 1 == COMMAND_LIMIT;
            }
            self.expire();
            for _ in 0..TURN_LIMIT {
                let Some(id) = self.ready.pop_front() else {
                    break;
                };
                if let Err(error) = self.turn(id) {
                    // A registration failure belongs to this PTY, not its peers.
                    let mut entry = self.nodes.remove(&id).unwrap();
                    if let Some(at) = entry.deadline {
                        self.deadlines.remove(&(at, id));
                    }
                    let _ = entry.disarm(self.poll.registry(), 0..SOURCES);
                    if let Some(state) = &mut entry.node.io {
                        state.fail(error);
                    }
                }
            }
            let timeout = if commands_pending || !self.ready.is_empty() {
                Some(Duration::ZERO)
            } else {
                self.deadlines
                    .first()
                    .map(|(at, _)| at.saturating_duration_since(Instant::now()))
            };
            match poll(&mut self.poll, &mut self.events, timeout) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            for event in &self.events {
                if event.token() == WAKE {
                    continue;
                }
                let id = event.token().0 / SOURCES;
                let source = event.token().0 % SOURCES;
                let Some(entry) = self.nodes.get_mut(&id) else {
                    continue;
                };
                // A source may have been removed after its event was queued.
                if entry.registered[source].is_none() {
                    continue;
                }
                entry.event(source, event);
                if !entry.queued {
                    entry.queued = true;
                    self.ready.push_back(id);
                }
            }
        }
    }

    fn expire(&mut self) {
        let now = Instant::now();
        while let Some(&(at, id)) = self.deadlines.first() {
            if at > now {
                break;
            }
            self.deadlines.pop_first();
            let entry = self.nodes.get_mut(&id).unwrap();
            entry.deadline = None;
            if !entry.queued {
                entry.queued = true;
                self.ready.push_back(id);
            }
        }
    }

    fn turn(&mut self, id: usize) -> io::Result<()> {
        let entry = self.nodes.get_mut(&id).unwrap();
        entry.queued = false;
        let ready = std::mem::take(&mut entry.ready);
        let touches_io = entry.node.fresh || ready.shutdown || ready.io.any();
        let retired = entry.node.turn(ready);
        if retired.is_some() {
            // State keeps every descriptor alive until its registrations end.
            entry.disarm(self.poll.registry(), INPUT..SOURCES)?;
            drop(retired);
        }
        let finished = entry.node.finished();
        let deadline = (!entry.node.reaped)
            .then(|| entry.node.process.deadline())
            .flatten();
        if entry.deadline != deadline || finished {
            if let Some(at) = entry.deadline.take() {
                self.deadlines.remove(&(at, id));
            }
            if !finished {
                if let Some(at) = deadline {
                    self.deadlines.insert((at, id));
                    entry.deadline = Some(at);
                }
            }
        }
        if finished {
            entry.disarm(self.poll.registry(), 0..SOURCES)?;
            self.nodes.remove(&id);
        } else {
            entry.arm(self.poll.registry(), id, touches_io)?;
            // XNU can enqueue NOTE_EXIT before waitpid can reap. The inner
            // kqueue remains readable, but the outer EV_CLEAR edge was consumed.
            #[cfg(target_os = "macos")]
            if ready.exited
                && let Some(fd) = entry.registered[EXIT]
            {
                self.poll.registry().reregister(
                    &mut SourceFd(&fd),
                    Token(id * SOURCES + EXIT),
                    Interest::READABLE,
                )?;
            }
        }
        Ok(())
    }

    fn fail(&mut self, error: io::Error, accepting: &Mutex<bool>) {
        // Serialize with sends so every accepted node receives the failure.
        // Reject new work before taking the final command snapshot.
        let queued: Vec<_> = {
            let mut accepting = accepting.lock().unwrap();
            *accepting = false;
            self.commands.try_iter().collect()
        };
        let kind = error.kind();
        let message = error.to_string();
        for entry in self.nodes.values_mut() {
            let _ = entry.disarm(self.poll.registry(), 0..SOURCES);
            if let Some(state) = &mut entry.node.io {
                state.fail(io::Error::new(kind, message.clone()));
            }
        }
        let mut queued = queued;
        for node in &mut queued {
            if let Some(state) = &mut node.io {
                state.fail(io::Error::new(kind, message.clone()));
            }
        }
        // Publish every failure before Process drops kill and reap children.
        self.nodes.clear();
        drop(queued);
    }
}

pub(super) fn run(poll: Poll, commands: Receiver<Node>, accepting: Arc<Mutex<bool>>) {
    let mut reactor = Reactor {
        poll,
        events: Events::with_capacity(256),
        commands,
        nodes: HashMap::new(),
        ready: VecDeque::new(),
        deadlines: BTreeSet::new(),
        next_id: 1,
    };
    if let Err(error) = reactor.run() {
        reactor.fail(error, &accepting);
    }
}

#[cfg(test)]
mod tests;
