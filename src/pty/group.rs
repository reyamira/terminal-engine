//! The same bounded poll reactor serves private and shared process groups.
mod io;

use super::{Notification, input, lifecycle::Process, output};
use crate::transport_experiment::Backend;
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use std::{
    fs::File,
    io as stdio,
    os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

const SHARDS: usize = 4;
const COMMAND_LIMIT: usize = 64;
static NEXT_SHARD: AtomicUsize = AtomicUsize::new(0);
static GROUPS: LazyLock<[Mutex<Option<Arc<Client>>>; SHARDS + 2]> =
    LazyLock::new(|| std::array::from_fn(|_| Mutex::new(None)));

struct Client {
    commands: Sender<Node>,
    wake: Arc<Notification>,
}

pub(super) struct Handle {
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl Handle {
    pub(super) fn join(self) {
        let _ = self.done.recv();
        if let Some(thread) = self.thread {
            let _ = thread.join();
        }
    }
}

pub(super) fn start(
    process: Process,
    io: Option<(File, input::Consumer, output::Output)>,
    backend: Backend,
) -> stdio::Result<Handle> {
    let (complete, done) = mpsc::channel();
    let node = Node {
        process,
        io: io.map(|(master, writes, reads)| io::State::new(master, writes, reads)),
        reaped: false,
        shutting_down: false,
        fresh: true,
        _complete: complete,
    };
    let group = match backend {
        Backend::Sharded => Some(NEXT_SHARD.fetch_add(1, Ordering::Relaxed) % SHARDS),
        Backend::SharedSupervisor => Some(SHARDS),
        Backend::Unified => Some(SHARDS + 1),
        Backend::Dedicated | Backend::Mio | Backend::Integrated => None,
    };
    let Some(group) = group else {
        let thread = thread::Builder::new()
            .name("pty-integrated".into())
            .spawn(move || run(vec![node], None))?;
        return Ok(Handle {
            done,
            thread: Some(thread),
        });
    };
    let mut global = GROUPS[group].lock().unwrap();
    let client = match &*global {
        Some(client) => client.clone(),
        None => {
            let wake = Arc::new(Notification::new()?);
            let (commands, receiver) = mpsc::channel();
            let client = Arc::new(Client {
                commands,
                wake: wake.clone(),
            });
            thread::Builder::new()
                .name(format!("pty-group-{group}"))
                .spawn(move || run(Vec::new(), Some((receiver, wake))))?;
            *global = Some(client.clone());
            client
        }
    };
    drop(global);
    client
        .commands
        .send(node)
        .map_err(|_| stdio::Error::other("PTY process group stopped"))?;
    loop {
        match client.wake.try_notify() {
            Err(error) if error.kind() == stdio::ErrorKind::Interrupted => continue,
            result => result?,
        }
        break;
    }
    Ok(Handle { done, thread: None })
}

struct Node {
    process: Process,
    io: Option<io::State>,
    reaped: bool,
    shutting_down: bool,
    fresh: bool,
    // Dropping the sender releases join only after the owned resources close.
    _complete: Sender<()>,
}

impl Node {
    fn turn(&mut self, ready: Ready) {
        let shutdown = ready.shutdown && !self.shutting_down;
        if shutdown {
            self.shutting_down = true;
            self.io = None;
        }
        if !self.reaped
            && (shutdown
                || ready.exited
                || (self.fresh && self.process.monitor_fd().is_none())
                || self
                    .process
                    .deadline()
                    .is_some_and(|at| at <= Instant::now()))
        {
            self.reaped = self.process.advance(shutdown, ready.exited);
        }
        if let Some(io) = &mut self.io {
            if self.fresh || ready.io.any() {
                if !io.turn(ready.io) {
                    self.io = None;
                }
            }
        }
        self.fresh = false;
    }

    fn finished(&self) -> bool {
        self.reaped && self.io.is_none()
    }
}

#[derive(Clone, Copy, Default)]
struct Ready {
    shutdown: bool,
    exited: bool,
    io: io::Ready,
}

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
    fds: Vec<PollFd<'static>>,
    sources: Vec<Source>,
    ready: Vec<Ready>,
}

impl Poller {
    fn add(&mut self, fd: RawFd, events: PollFlags, source: Source) {
        // The reactor owns every descriptor (or its Arc). It clears this array
        // before it mutates or removes any owner, and never shares it elsewhere.
        let fd = unsafe { BorrowedFd::borrow_raw(fd) };
        self.fds.push(PollFd::new(fd, events));
        self.sources.push(source);
    }

    fn wait(
        &mut self,
        nodes: &[Node],
        wake: Option<&Notification>,
        commands_pending: bool,
    ) -> Result<(), Errno> {
        self.ready.clear();
        self.ready.resize(nodes.len(), Ready::default());
        if let Some(wake) = wake {
            self.add(
                wake.as_fd().as_raw_fd(),
                PollFlags::POLLIN,
                Source::Commands,
            );
        }
        let mut deadline = None;
        for (index, node) in nodes.iter().enumerate() {
            if !node.shutting_down {
                self.add(
                    node.process.shutdown_fd().as_raw_fd(),
                    PollFlags::POLLIN,
                    Source::Shutdown(index),
                );
            }
            if !node.reaped {
                if let Some(fd) = node.process.monitor_fd() {
                    self.add(fd.as_raw_fd(), PollFlags::POLLIN, Source::Exit(index));
                }
                if let Some(at) = node.process.deadline() {
                    deadline = Some(deadline.map_or(at, |current: Instant| current.min(at)));
                }
            }
            if let Some(io) = &node.io {
                if let Some(fd) = io.input_fd() {
                    self.add(fd, PollFlags::POLLIN, Source::Input(index));
                }
                self.add(io.capacity_fd(), PollFlags::POLLIN, Source::Capacity(index));
                let interest = io.interest();
                // A full, read-only PTY must not spin on POLLHUP. Its capacity
                // notification remains active, independently of child exit.
                if !interest.is_empty() {
                    self.add(io.master_fd(), interest, Source::Master(index));
                }
            }
        }
        let timeout = if commands_pending {
            PollTimeout::ZERO
        } else if let Some(at) = deadline {
            let remaining = at.saturating_duration_since(Instant::now());
            // Round up so a sub-millisecond deadline cannot cause a busy loop.
            let millis = remaining
                .as_nanos()
                .div_ceil(1_000_000)
                .min(i32::MAX as u128);
            PollTimeout::try_from(millis as i32).unwrap()
        } else {
            PollTimeout::NONE
        };
        let result = poll(&mut self.fds, timeout);
        if result.is_ok() {
            let failure = PollFlags::POLLERR | PollFlags::POLLHUP | PollFlags::POLLNVAL;
            for (fd, source) in self.fds.iter().zip(&self.sources) {
                let events = fd.revents().unwrap_or(PollFlags::POLLNVAL);
                if events.is_empty() {
                    continue;
                }
                match *source {
                    Source::Commands => {
                        if let Some(wake) = wake {
                            if io::drain(wake.as_fd()).is_err() || events.intersects(failure) {
                                self.fds.clear();
                                self.sources.clear();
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
        }
        self.fds.clear();
        self.sources.clear();
        result.map(|_| ())
    }
}

fn run(mut nodes: Vec<Node>, control: Option<(Receiver<Node>, Arc<Notification>)>) {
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
                node.turn(Ready::default());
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
            node.turn(*ready);
        }
        nodes.retain(|node| !node.finished());
    }
}
