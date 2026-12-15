//! One readiness dispatcher and a bounded service pool for engine-owned PTYs.
//! A session owns at most one turn. No descriptor remains registered while a
//! service worker owns it, so closure and descriptor reuse cannot race Mio.
use super::{input, output};
use mio::{Events, Interest, Poll, Registry, Token, Waker, unix::SourceFd};
use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{self, Write},
    os::fd::{AsFd, AsRawFd},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread,
};

#[cfg(feature = "transport-experiment")]
mod timing;

#[cfg(feature = "transport-experiment")]
pub(crate) fn report_timing() {
    timing::report();
}

const WAKE: Token = Token(0);
const WORKERS: usize = 2;
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
static CLIENT: LazyLock<Mutex<Option<Arc<Client>>>> = LazyLock::new(|| Mutex::new(None));

struct Client {
    commands: Sender<Command>,
    wake: Arc<Waker>,
}

impl Client {
    fn send(&self, command: Command) -> io::Result<()> {
        self.commands
            .send(command)
            .map_err(|_| io::Error::other("shared PTY I/O stopped"))?;
        loop {
            match self.wake.wake() {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }
}

pub(super) struct Handle {
    id: usize,
    client: Arc<Client>,
}

impl Handle {
    pub(super) fn join(self) {
        let (reply, done) = mpsc::sync_channel(1);
        if self.client.send(Command::Remove(self.id, reply)).is_ok() {
            // Drop the returned state here, not on the dispatcher. Finishing
            // output may call a host waker, which must not block readiness.
            drop(done.recv());
        }
    }
}

pub(super) fn start(
    master: File,
    writes: input::Consumer,
    reads: output::Output,
    stop: Arc<AtomicBool>,
) -> io::Result<Handle> {
    let mut global = CLIENT.lock().unwrap();
    let client = match &*global {
        Some(client) => client.clone(),
        None => {
            let client = launch()?;
            *global = Some(client.clone());
            client
        }
    };
    drop(global);
    // Tokens are never reused, including after a PTY descriptor is closed.
    let id = NEXT_ID
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
            id.checked_add(1).filter(|next| *next <= usize::MAX / 3)
        })
        .map_err(|_| io::Error::other("shared PTY token space exhausted"))?;
    client.send(Command::Add(
        id,
        State {
            master,
            writes: Some(writes),
            reads,
            stop,
            pending: None,
            offset: 0,
            eof: false,
        },
    ))?;
    Ok(Handle { id, client })
}

#[derive(Default)]
struct Ready {
    input: bool,
    capacity: bool,
    read: bool,
    write: bool,
    error: Option<io::Error>,
}

struct State {
    master: File,
    writes: Option<input::Consumer>,
    reads: output::Output,
    stop: Arc<AtomicBool>,
    pending: Option<Vec<u8>>,
    offset: usize,
    eof: bool,
}

impl State {
    fn turn(&mut self, ready: Ready) -> io::Result<Option<Interest>> {
        if self.stop.load(Ordering::Acquire) {
            return Ok(None);
        }
        if let Some(error) = ready.error {
            return Err(error);
        }
        let writes = self.writes.as_mut().unwrap();
        if ready.input {
            writes.drain_notification()?;
        }
        if ready.capacity {
            self.reads.drain_notification()?;
        }
        // One chunk and at most one read and write per turn bound service work.
        if ready.write {
            if let Some(bytes) = &self.pending {
                match self.master.write(&bytes[self.offset..]) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "PTY write returned zero",
                        ));
                    }
                    Ok(count) => {
                        self.reads.delivered(count);
                        self.offset += count;
                        if self.offset == bytes.len() {
                            writes.recycle(self.pending.take().unwrap());
                        }
                    }
                    Err(error) if retryable(&error) => {}
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => self.pending = None,
                    Err(error) => return Err(error),
                }
            }
        }
        if ready.read {
            match self.reads.read(&mut self.master) {
                Ok(Some(0)) => {
                    self.eof = true;
                    return Ok(None);
                }
                Ok(_) => {}
                Err(error) if retryable(&error) => {}
                Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                    self.eof = true;
                    return Ok(None);
                }
                Err(error) => return Err(error),
            }
        }
        if self.pending.is_none() {
            match writes.next_chunk() {
                Ok(bytes) => {
                    self.pending = bytes;
                    self.offset = 0;
                }
                // The producer's queue guard wakes us after unlocking. Never
                // wait behind a submit_reader, including during shutdown.
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        let interest = match (self.reads.can_read(), self.pending.is_some()) {
            (true, true) => Some(Interest::READABLE | Interest::WRITABLE),
            (true, false) => Some(Interest::READABLE),
            (false, true) => Some(Interest::WRITABLE),
            (false, false) => None,
        };
        // None means no master interest, not EOF. Notifications stay registered.
        Ok(interest)
    }
}

impl Drop for State {
    fn drop(&mut self) {
        drop(self.writes.take());
        self.reads.finish();
    }
}

fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

enum Command {
    Add(usize, State),
    Remove(usize, SyncSender<Option<State>>),
    Serviced {
        id: usize,
        result: Option<(State, Option<Interest>)>,
        #[cfg(feature = "transport-experiment")]
        completed_at: timing::Stamp,
    },
}

struct Job {
    id: usize,
    state: State,
    ready: Ready,
    #[cfg(feature = "transport-experiment")]
    queued_at: timing::Stamp,
}

struct Node {
    state: Option<State>,
    interest: Option<Interest>,
    registered: bool,
    ready: Ready,
    queued: bool,
    remove: Option<SyncSender<Option<State>>>,
    #[cfg(feature = "transport-experiment")]
    queued_at: timing::Stamp,
}

impl Node {
    fn registration(&mut self, registry: &Registry, id: usize, add: bool) -> io::Result<()> {
        #[cfg(feature = "transport-experiment")]
        let _timing = timing::Span::start(if add {
            timing::Stage::RegistrationAdd
        } else {
            timing::Stage::RegistrationRemove
        });
        let state = self.state.as_ref().unwrap();
        let input = state.writes.as_ref().unwrap().as_fd().as_raw_fd();
        let capacity = state.reads.as_fd().as_raw_fd();
        let master = state.master.as_raw_fd();
        if add {
            // Roll back partial registration before ownership leaves this node.
            registry.register(&mut SourceFd(&input), Token(id * 3), Interest::READABLE)?;
            if let Err(error) = registry.register(
                &mut SourceFd(&capacity),
                Token(id * 3 + 1),
                Interest::READABLE,
            ) {
                let _ = registry.deregister(&mut SourceFd(&input));
                return Err(error);
            }
            if let Some(interest) = self.interest {
                if let Err(error) =
                    registry.register(&mut SourceFd(&master), Token(id * 3 + 2), interest)
                {
                    let _ = registry.deregister(&mut SourceFd(&input));
                    let _ = registry.deregister(&mut SourceFd(&capacity));
                    return Err(error);
                }
            }
            self.registered = true;
            Ok(())
        } else {
            self.registered = false;
            // Always remove every source even if an earlier removal fails.
            let input_result = registry.deregister(&mut SourceFd(&input));
            let capacity_result = registry.deregister(&mut SourceFd(&capacity));
            let master_result = if self.interest.is_some() {
                registry.deregister(&mut SourceFd(&master))
            } else {
                Ok(())
            };
            input_result.and(capacity_result).and(master_result)
        }
    }
}

fn launch() -> io::Result<Arc<Client>> {
    let poll = Poll::new()?;
    let wake = Arc::new(Waker::new(poll.registry(), WAKE)?);
    let (commands, receiver) = mpsc::channel();
    let client = Arc::new(Client { commands, wake });
    // The dispatcher sends at most WORKERS jobs. Each session also owns at
    // most one queue entry, so readiness storms cannot grow the work queue.
    let (jobs, job_receiver) = mpsc::sync_channel::<Job>(WORKERS);
    let job_receiver = Arc::new(Mutex::new(job_receiver));
    for index in 0..WORKERS {
        let receiver = job_receiver.clone();
        let client = client.clone();
        thread::Builder::new()
            .name(format!("terminal-engine-pty-service-{index}"))
            .spawn(move || {
                loop {
                    let job = receiver.lock().unwrap().recv();
                    let Ok(Job {
                        id,
                        mut state,
                        ready,
                        #[cfg(feature = "transport-experiment")]
                        queued_at,
                    }) = job
                    else {
                        break;
                    };
                    #[cfg(feature = "transport-experiment")]
                    queued_at.record(timing::Stage::WorkerQueue);
                    #[cfg(feature = "transport-experiment")]
                    let service_timing = timing::Span::start(timing::Stage::Service);
                    let stopped = state.stop.load(Ordering::Acquire);
                    let result = if stopped {
                        None
                    } else {
                        match state.turn(ready) {
                            Ok(interest) => {
                                if state.eof || state.stop.load(Ordering::Acquire) {
                                    None
                                } else {
                                    Some(interest)
                                }
                            }
                            Err(error) => {
                                state.writes.as_mut().unwrap().fail(error);
                                None
                            }
                        }
                    };
                    let result = result.map(|interest| (state, interest));
                    #[cfg(feature = "transport-experiment")]
                    drop(service_timing);
                    if client
                        .send(Command::Serviced {
                            id,
                            result,
                            #[cfg(feature = "transport-experiment")]
                            completed_at: timing::Stamp::now(),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })?;
    }
    thread::Builder::new()
        .name("terminal-engine-pty-mio".into())
        .spawn(move || {
            dispatch(poll, receiver, jobs);
        })?;
    Ok(client)
}

fn dispatch(mut poll: Poll, commands: Receiver<Command>, jobs: SyncSender<Job>) {
    let mut events = Events::with_capacity(256);
    let mut nodes: HashMap<usize, Node> = HashMap::new();
    let mut ready = VecDeque::new();
    let mut active = 0;
    loop {
        while let Ok(command) = commands.try_recv() {
            match command {
                Command::Add(id, state) => {
                    nodes.insert(
                        id,
                        Node {
                            state: Some(state),
                            interest: None,
                            registered: false,
                            ready: Ready::default(),
                            queued: true,
                            remove: None,
                            #[cfg(feature = "transport-experiment")]
                            queued_at: timing::Stamp::now(),
                        },
                    );
                    ready.push_back(id);
                }
                Command::Remove(id, reply) => {
                    if nodes.get(&id).is_some_and(|node| node.state.is_none()) {
                        nodes.get_mut(&id).unwrap().remove = Some(reply);
                    } else if let Some(mut node) = nodes.remove(&id) {
                        if node.registered {
                            let _ = node.registration(poll.registry(), id, false);
                        }
                        let _ = reply.send(node.state.take());
                    } else {
                        let _ = reply.send(None);
                    }
                }
                Command::Serviced {
                    id,
                    result,
                    #[cfg(feature = "transport-experiment")]
                    completed_at,
                } => {
                    #[cfg(feature = "transport-experiment")]
                    completed_at.record(timing::Stage::CompletionQueue);
                    #[cfg(feature = "transport-experiment")]
                    let _timing = timing::Span::start(timing::Stage::Completion);
                    active -= 1;
                    let Some(mut node) = nodes.remove(&id) else {
                        continue;
                    };
                    if let Some(reply) = node.remove.take() {
                        let _ = reply.send(result.map(|(state, _)| state));
                    } else if let Some((state, interest)) = result {
                        node.state = Some(state);
                        node.interest = interest;
                        if let Err(error) = node.registration(poll.registry(), id, true) {
                            node.ready.error = Some(error);
                            node.queued = true;
                            #[cfg(feature = "transport-experiment")]
                            {
                                node.queued_at = timing::Stamp::now();
                            }
                            ready.push_back(id);
                        }
                        nodes.insert(id, node);
                    }
                }
            }
        }
        while active < WORKERS {
            let Some(id) = ready.pop_front() else { break };
            let Some(node) = nodes.get_mut(&id) else {
                continue;
            };
            #[cfg(feature = "transport-experiment")]
            std::mem::take(&mut node.queued_at).record(timing::Stage::ReadyQueue);
            #[cfg(feature = "transport-experiment")]
            let _timing = timing::Span::start(timing::Stage::Dispatch);
            node.queued = false;
            if node.registered {
                if let Err(error) = node.registration(poll.registry(), id, false) {
                    node.ready.error = Some(error);
                }
            }
            let job = Job {
                id,
                state: node.state.take().unwrap(),
                ready: std::mem::take(&mut node.ready),
                #[cfg(feature = "transport-experiment")]
                queued_at: timing::Stamp::now(),
            };
            if jobs.send(job).is_err() {
                return;
            }
            active += 1;
        }
        match poll.poll(&mut events, None) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                // Poll failure is terminal. Give idle sessions to the workers
                // for error publication, then close the command receiver.
                for (id, mut node) in nodes {
                    if let Some(state) = node.state.take() {
                        let _ = jobs.send(Job {
                            id,
                            state,
                            ready: Ready {
                                error: Some(io::Error::new(error.kind(), error.to_string())),
                                ..Ready::default()
                            },
                            #[cfg(feature = "transport-experiment")]
                            queued_at: timing::Stamp::now(),
                        });
                    }
                }
                return;
            }
        }
        for event in &events {
            if event.token() == WAKE {
                continue;
            }
            let id = event.token().0 / 3;
            let Some(node) = nodes.get_mut(&id) else {
                continue;
            };
            // A batch can contain stale events after sources are deregistered.
            if node.state.is_none() || !node.registered {
                continue;
            }
            match event.token().0 % 3 {
                0 => node.ready.input = true,
                1 => node.ready.capacity = true,
                _ => {
                    node.ready.read |=
                        event.is_readable() || event.is_read_closed() || event.is_error();
                    node.ready.write |= event.is_writable() || event.is_write_closed();
                }
            }
            if !node.queued {
                node.queued = true;
                #[cfg(feature = "transport-experiment")]
                {
                    node.queued_at = timing::Stamp::now();
                }
                ready.push_back(id);
            }
        }
    }
}

#[cfg(test)]
mod tests;
