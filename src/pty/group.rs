//! Direct, readiness-driven PTY shards and their scan-based poll control.
mod kernel;
mod poll;

use super::{Notification, input, io, lifecycle::Process, output};
use crate::transport_experiment::Backend;
use std::{
    fs::File,
    io as stdio,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

const MAX_SHARDS: usize = 64;
const COMMAND_LIMIT: usize = 64;
static KERNEL_GROUPS: LazyLock<Pool> = LazyLock::new(Pool::new);
static POLL_GROUPS: LazyLock<Pool> = LazyLock::new(Pool::new);

struct Pool {
    live: AtomicUsize,
    slots: Mutex<[Option<Arc<Client>>; MAX_SHARDS]>,
}

impl Pool {
    fn new() -> Self {
        Self {
            live: AtomicUsize::new(0),
            slots: Mutex::new(std::array::from_fn(|_| None)),
        }
    }

    fn start(&'static self, mut node: Node, backend: Backend) -> stdio::Result<()> {
        // Reserve the new session before choosing an adaptive shard limit.
        let active = self.live.fetch_add(1, Ordering::Relaxed) + 1;
        node.live.backend = Some(&self.live);
        let allowed = crate::transport_experiment::shard_limit(active);
        let mut slots = self.slots.lock().unwrap();
        let index = (0..allowed)
            .min_by_key(|&index| {
                slots[index]
                    .as_ref()
                    .map_or(0, |client| client.live.load(Ordering::Relaxed))
            })
            .unwrap();
        let slot = &mut slots[index];
        let client = match slot {
            Some(client) => client.clone(),
            None => {
                let client = Client::launch(backend, index)?;
                *slot = Some(client.clone());
                client
            }
        };
        node.live.assign(&client.live);
        let client = match client.commands.send(node) {
            Ok(()) => client,
            Err(error) => {
                // A failed reactor leaves a disconnected channel, not a dead
                // slot that would reject every future session assigned here.
                *slot = None;
                let mut node = error.0;
                node.live.unassign();
                let client = Client::launch(backend, index)?;
                *slot = Some(client.clone());
                node.live.assign(&client.live);
                client
                    .commands
                    .send(node)
                    .map_err(|_| stdio::Error::other("PTY process group stopped"))?;
                client
            }
        };
        drop(slots);
        client.notify()
    }
}

enum Wake {
    Kernel(Arc<mio::Waker>),
    Poll(Arc<Notification>),
}

struct Client {
    commands: Sender<Node>,
    wake: Wake,
    live: Arc<AtomicUsize>,
}

impl Client {
    fn launch(backend: Backend, index: usize) -> stdio::Result<Arc<Self>> {
        let (commands, receiver) = mpsc::channel();
        let wake = match backend {
            Backend::Sharded => {
                let poll = mio::Poll::new()?;
                let wake = Arc::new(mio::Waker::new(poll.registry(), kernel::WAKE)?);
                thread::Builder::new()
                    .name(format!("pty-kernel-{index}"))
                    .spawn(move || kernel::run(poll, receiver))?;
                Wake::Kernel(wake)
            }
            Backend::PollSharded => {
                let wake = Arc::new(Notification::new()?);
                let control = Some((receiver, wake.clone()));
                thread::Builder::new()
                    .name(format!("pty-poll-{index}"))
                    .spawn(move || poll::run(Vec::new(), control))?;
                Wake::Poll(wake)
            }
            Backend::Dedicated | Backend::Integrated => unreachable!("private backend"),
        };
        Ok(Arc::new(Self {
            commands,
            wake,
            live: Arc::new(AtomicUsize::new(0)),
        }))
    }

    fn notify(&self) -> stdio::Result<()> {
        loop {
            let result = match &self.wake {
                Wake::Kernel(wake) => wake.wake(),
                Wake::Poll(wake) => wake.try_notify(),
            };
            match result {
                Err(error) if error.kind() == stdio::ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }
}

#[derive(Default)]
struct Live {
    backend: Option<&'static AtomicUsize>,
    shard: Option<Arc<AtomicUsize>>,
}

impl Live {
    fn assign(&mut self, live: &Arc<AtomicUsize>) {
        live.fetch_add(1, Ordering::Relaxed);
        self.shard = Some(live.clone());
    }

    fn unassign(&mut self) {
        if let Some(live) = self.shard.take() {
            live.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.unassign();
        if let Some(live) = self.backend {
            live.fetch_sub(1, Ordering::Relaxed);
        }
    }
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
    io: (File, input::Consumer, output::Output),
    backend: Backend,
) -> stdio::Result<Handle> {
    let (complete, done) = mpsc::channel();
    let (master, writes, reads) = io;
    let node = Node {
        process,
        io: Some(io::State::new(master, writes, reads)),
        reaped: false,
        shutting_down: false,
        fresh: true,
        live: Live::default(),
        _complete: complete,
    };
    let pool = match backend {
        Backend::Sharded => &*KERNEL_GROUPS,
        Backend::PollSharded => &*POLL_GROUPS,
        Backend::Integrated => {
            let thread = thread::Builder::new()
                .name("pty-integrated".into())
                .spawn(move || poll::run(vec![node], None))?;
            return Ok(Handle {
                done,
                thread: Some(thread),
            });
        }
        Backend::Dedicated => unreachable!("dedicated transport uses private workers"),
    };
    pool.start(node, backend)?;
    Ok(Handle { done, thread: None })
}

struct Node {
    process: Process,
    io: Option<io::State>,
    reaped: bool,
    shutting_down: bool,
    fresh: bool,
    live: Live,
    // Drop resources and live counts before releasing join.
    _complete: Sender<()>,
}

impl Node {
    fn turn(&mut self, ready: Ready) -> Option<io::State> {
        let mut retired = None;
        let shutdown = ready.shutdown && !self.shutting_down;
        if shutdown {
            self.shutting_down = true;
            retired = self.io.take();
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
                    retired = self.io.take();
                }
            }
        }
        self.fresh = false;
        // Keep descriptors alive until the reactor removes their registrations.
        retired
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
