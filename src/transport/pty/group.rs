//! Direct, readiness-driven PTY shards.
mod kernel;

use super::{input, io, lifecycle::Process, output};
use std::{
    fs::File,
    io as stdio,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
};
use web_time::Instant;

const MAX_SHARDS: usize = 64;
const COMMAND_LIMIT: usize = 64;
static GROUPS: LazyLock<Pool> = LazyLock::new(Pool::new);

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

    fn start(&'static self, mut node: Node) -> stdio::Result<()> {
        // Reserve the new session before choosing an adaptive shard limit.
        let active = self.live.fetch_add(1, Ordering::Relaxed) + 1;
        node.live.backend = Some(&self.live);
        let allowed = crate::transport::shard_limit(active);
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
                let client = Client::launch(index)?;
                *slot = Some(client.clone());
                client
            }
        };
        node.live.assign(&client.live);
        let client = match client.send(node) {
            Ok(()) => client,
            Err(mut node) => {
                // A failed reactor rejects admission before draining its channel.
                // Replace the slot so future sessions can use a fresh reactor.
                *slot = None;
                node.live.unassign();
                let client = Client::launch(index)?;
                *slot = Some(client.clone());
                node.live.assign(&client.live);
                client
                    .send(node)
                    .map_err(|_| stdio::Error::other("PTY process group stopped"))?;
                client
            }
        };
        drop(slots);
        client.notify()
    }
}

struct Client {
    commands: Sender<Node>,
    wake: mio::Waker,
    live: Arc<AtomicUsize>,
    accepting: Arc<Mutex<bool>>,
}

impl Client {
    fn launch(index: usize) -> stdio::Result<Arc<Self>> {
        let (commands, receiver) = mpsc::channel();
        let poll = mio::Poll::new()?;
        let wake = mio::Waker::new(poll.registry(), kernel::WAKE)?;
        let accepting = Arc::new(Mutex::new(true));
        let reactor_accepting = accepting.clone();
        thread::Builder::new()
            .name(format!("pty-shard-{index}"))
            .spawn(move || kernel::run(poll, receiver, reactor_accepting))?;
        Ok(Arc::new(Self {
            commands,
            wake,
            live: Arc::new(AtomicUsize::new(0)),
            accepting,
        }))
    }

    fn send(&self, node: Node) -> Result<(), Node> {
        // Failure closes admission before draining accepted commands.
        let accepting = self.accepting.lock().unwrap();
        if !*accepting {
            return Err(node);
        }
        self.commands.send(node).map_err(|error| error.0)
    }

    fn notify(&self) -> stdio::Result<()> {
        loop {
            match self.wake.wake() {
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
}

impl Handle {
    pub(super) fn join(self) {
        let _ = self.done.recv();
    }
}

pub(super) fn start(
    process: Process,
    io: (Arc<File>, input::Consumer, output::Output),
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
    GROUPS.start(node)?;
    Ok(Handle { done })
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
