mod frame;
pub mod input;
mod pty;
#[cfg(test)]
mod tests;

pub use frame::Frame;
pub use input::BrowserInput;

use anyhow::{Result, anyhow, bail};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    io::{self, Read, Write},
    os::fd::AsFd,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use terminal_engine::{HostTransport, PtySize, ScrollNavigation, SessionOptions, View};
use tokio::sync::{oneshot, watch};

const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const COMMAND_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOutcome {
    Written,
    Interrupted,
    Rejected,
}

type Reply<T> = oneshot::Sender<Result<T>>;
enum Command {
    Input(BrowserInput, Arc<AtomicBool>, Reply<InputOutcome>),
    Resize(u16, u16, Reply<()>),
    CreateView(u64, Reply<()>),
    SnapshotView(u64, Reply<Arc<Frame>>),
    ScrollView(u64, i32, Reply<()>),
    RemoveView(u64),
}

struct Shared {
    commands: mpsc::SyncSender<Command>,
    wake: Mutex<UnixStream>,
    stopped: Arc<AtomicBool>,
    owner: Mutex<Option<std::thread::JoinHandle<()>>>,
    updates: watch::Sender<u64>,
}
impl Shared {
    fn wake(&self) {
        if let Ok(mut wake) = self.wake.lock() {
            let _ = wake.write(&[1]); // A full socket already guarantees a wake.
        }
    }
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wake();
        if let Some(owner) = self.owner.lock().unwrap().take() {
            let _ = owner.join();
        }
    }
}
impl Drop for Shared {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
pub struct Session {
    shared: Arc<Shared>,
}
impl Session {
    pub fn spawn(command: Vec<String>, columns: u16, rows: u16) -> Result<Self> {
        frame::validate_size(columns, rows)?;
        if command.is_empty() {
            bail!("a command is required");
        }
        let (wake, receiver_wake) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        receiver_wake.set_nonblocking(true)?;
        let (commands, receiver) = mpsc::sync_channel(COMMAND_CAPACITY);
        let (updates, _) = watch::channel(0);
        let stopped = Arc::new(AtomicBool::new(false));
        let (started, ready) = mpsc::sync_channel(1);
        let actor = ActorContext {
            receiver,
            wake: receiver_wake,
            stopped: stopped.clone(),
            updates: updates.clone(),
        };
        let owner = std::thread::Builder::new()
            .name("browser-pty".into())
            .spawn(move || match Driver::new(command, columns, rows, actor) {
                Ok(mut driver) => {
                    let _ = started.send(Ok(()));
                    if let Err(error) = driver.run() {
                        eprintln!("browser PTY stopped: {error}");
                    }
                }
                Err(error) => {
                    let _ = started.send(Err(error));
                }
            })?;
        ready
            .recv()
            .map_err(|_| anyhow!("PTY owner stopped during startup"))??;
        Ok(Self {
            shared: Arc::new(Shared {
                commands,
                wake: Mutex::new(wake),
                stopped,
                owner: Mutex::new(Some(owner)),
                updates,
            }),
        })
    }

    fn send(&self, command: Command) -> Result<()> {
        if self.shared.stopped.load(Ordering::Acquire) {
            bail!("session stopped");
        }
        self.shared
            .commands
            .try_send(command)
            .map_err(|_| anyhow!("session request queue is full or closed"))?;
        self.shared.wake();
        Ok(())
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.shared.updates.subscribe()
    }
    /// Wake pending writes when a writer lease changes, without polling.
    pub fn wake(&self) {
        self.shared.wake();
    }
    pub fn queue_input(
        &self,
        input: BrowserInput,
        authorized: Arc<AtomicBool>,
    ) -> Result<oneshot::Receiver<Result<InputOutcome>>> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Input(input, authorized, tx))?;
        Ok(rx)
    }
    pub async fn resize(&self, columns: u16, rows: u16) -> Result<()> {
        frame::validate_size(columns, rows)?;
        let (tx, rx) = oneshot::channel();
        self.send(Command::Resize(columns, rows, tx))?;
        rx.await
            .map_err(|_| anyhow!("session stopped during resize"))?
    }
    pub async fn create_view(&self, id: u64) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::CreateView(id, tx))?;
        rx.await
            .map_err(|_| anyhow!("session stopped during attach"))?
    }
    pub async fn snapshot_view(&self, id: u64) -> Result<Arc<Frame>> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::SnapshotView(id, tx))?;
        rx.await
            .map_err(|_| anyhow!("session stopped during capture"))?
    }
    pub async fn scroll_view(&self, id: u64, lines: i32) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::ScrollView(id, lines, tx))?;
        rx.await
            .map_err(|_| anyhow!("session stopped during scroll"))?
    }
    pub fn remove_view(&self, id: u64) {
        let _ = self.send(Command::RemoveView(id));
    }
    pub fn shutdown(&self) {
        self.shared.stop();
    }
}

struct CaptureTransport {
    bytes: Rc<RefCell<Vec<u8>>>,
    master: Arc<std::fs::File>,
}
impl Write for CaptureTransport {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut buffer = self.bytes.borrow_mut();
        if buffer.len().saturating_add(bytes.len()) > MAX_CAPTURE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "encoded input or terminal replies exceed 64 KiB",
            ));
        }
        buffer.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl HostTransport for CaptureTransport {
    fn resize(&mut self, size: PtySize) -> io::Result<()> {
        pty::resize(&self.master, size)
    }
}

struct PendingWrite {
    bytes: Vec<u8>,
    offset: usize,
    authorized: Option<Arc<AtomicBool>>,
    reply: Option<Reply<InputOutcome>>,
}
struct ActorContext {
    receiver: mpsc::Receiver<Command>,
    wake: UnixStream,
    stopped: Arc<AtomicBool>,
    updates: watch::Sender<u64>,
}
struct Driver {
    context: ActorContext,
    pty: pty::Pty,
    engine: terminal_engine::Session,
    views: HashMap<u64, View>,
    captured: Rc<RefCell<Vec<u8>>>,
    writes: VecDeque<PendingWrite>,
    closed: bool,
    dirty: bool,
}
impl Driver {
    fn new(command: Vec<String>, columns: u16, rows: u16, context: ActorContext) -> Result<Self> {
        let pty = pty::Pty::spawn(command, columns, rows)?;
        let captured = Rc::new(RefCell::new(Vec::new()));
        let mut options = SessionOptions::bounded();
        options.columns = u32::from(columns);
        options.rows = u32::from(rows);
        crate::graphics::configure(&mut options);
        options.clipboard_read = false;
        options.clipboard_write = false;
        let engine = terminal_engine::Session::attach(
            options,
            CaptureTransport {
                bytes: captured.clone(),
                master: pty.master.clone(),
            },
        )?;
        Ok(Self {
            context,
            pty,
            engine,
            views: HashMap::new(),
            captured,
            writes: VecDeque::new(),
            closed: false,
            dirty: false,
        })
    }
    // Only materialize a viewport after its consumer acknowledges the previous frame.
    fn publish(&mut self) {
        if !self.dirty {
            return;
        }
        self.context
            .updates
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        self.dirty = false;
    }
    fn collect_replies(&mut self) -> Result<()> {
        let bytes = std::mem::take(&mut *self.captured.borrow_mut());
        if !bytes.is_empty() {
            if self.writes.len() >= COMMAND_CAPACITY {
                bail!("terminal reply queue exceeded its bound");
            }
            self.writes.push_back(PendingWrite {
                bytes,
                offset: 0,
                authorized: None,
                reply: None,
            });
        }
        Ok(())
    }
    fn command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Input(input, authorized, reply) => {
                if self.closed
                    || !authorized.load(Ordering::Acquire)
                    || self.writes.len() >= COMMAND_CAPACITY
                {
                    let _ = reply.send(Ok(InputOutcome::Rejected));
                    return Ok(());
                }
                self.collect_replies()?;
                if self.writes.len() >= COMMAND_CAPACITY {
                    let _ = reply.send(Ok(InputOutcome::Rejected));
                    return Ok(());
                }
                let result = input::encode(&mut self.engine, input);
                let bytes = std::mem::take(&mut *self.captured.borrow_mut());
                if result.is_err() {
                    // Nothing reached the PTY. A validation failure is not an interrupted write.
                    let _ = reply.send(Ok(InputOutcome::Rejected));
                    return Ok(());
                }
                self.writes.push_back(PendingWrite {
                    bytes,
                    offset: 0,
                    authorized: Some(authorized),
                    reply: Some(reply),
                });
                self.dirty = true;
            }
            Command::Resize(columns, rows, reply) => {
                let result = self
                    .engine
                    .resize(columns.into(), rows.into(), 8, 16)
                    .map_err(Into::into);
                self.dirty = true;
                let _ = reply.send(result);
            }
            Command::CreateView(id, reply) => {
                let result = if self.views.len() >= 16 {
                    Err(anyhow!("observer limit reached"))
                } else {
                    self.engine
                        .view()
                        .map(|view| {
                            self.views.insert(id, view);
                        })
                        .map_err(Into::into)
                };
                let _ = reply.send(result);
            }
            Command::SnapshotView(id, reply) => {
                let result = self
                    .views
                    .get_mut(&id)
                    .ok_or_else(|| anyhow!("observer not attached"))
                    .and_then(|view| frame::capture_view(&self.engine, view).map(Arc::new));
                let _ = reply.send(result);
            }
            Command::ScrollView(id, lines, reply) => {
                let result = self
                    .views
                    .get_mut(&id)
                    .ok_or_else(|| anyhow!("observer not attached"))
                    .and_then(|view| {
                        view.scroll(ScrollNavigation::Delta {
                            delta: -i64::from(lines),
                        })
                        .map_err(Into::into)
                    });
                self.dirty = true;
                let _ = reply.send(result);
            }
            Command::RemoveView(id) => {
                self.views.remove(&id);
            }
        }
        Ok(())
    }
    fn write_pending(&mut self) -> Result<()> {
        while let Some(write) = self.writes.front_mut() {
            if write
                .authorized
                .as_ref()
                .is_some_and(|lease| !lease.load(Ordering::Acquire))
            {
                let mut write = self.writes.pop_front().unwrap();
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
                let mut write = self.writes.pop_front().unwrap();
                if let Some(reply) = write.reply.take() {
                    let _ = reply.send(Ok(InputOutcome::Written));
                }
                continue;
            }
            // The lease check directly precedes every nonblocking OS write.
            match (&*self.pty.master).write(&write.bytes[write.offset..]) {
                Ok(0) => {
                    self.close_input();
                    return Ok(());
                }
                Ok(count) => write.offset += count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error)
                    if error.raw_os_error() == Some(libc::EIO)
                        || error.kind() == io::ErrorKind::BrokenPipe =>
                {
                    self.close_input();
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
    fn close_input(&mut self) {
        for mut write in self.writes.drain(..) {
            if let Some(reply) = write.reply.take() {
                let _ = reply.send(Ok(if write.offset == 0 {
                    InputOutcome::Rejected
                } else {
                    InputOutcome::Interrupted
                }));
            }
        }
    }
    fn run(&mut self) -> Result<()> {
        let mut buffer = [0u8; 16 * 1024];
        while !self.context.stopped.load(Ordering::Acquire) {
            // Bound each host turn so a busy client cannot starve PTY output.
            for _ in 0..COMMAND_CAPACITY {
                match self.context.receiver.try_recv() {
                    Ok(command) => self.command(command)?,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            }
            self.collect_replies()?;
            self.write_pending()?;
            self.publish();
            let mut interests = PollFlags::POLLIN;
            if !self.writes.is_empty() {
                interests |= PollFlags::POLLOUT;
            }
            let mut descriptors = [
                PollFd::new(self.context.wake.as_fd(), PollFlags::POLLIN),
                PollFd::new(self.pty.master.as_fd(), interests),
            ];
            let count = if self.closed { 1 } else { 2 };
            match poll(&mut descriptors[..count], PollTimeout::NONE) {
                Err(nix::errno::Errno::EINTR) => continue,
                Err(error) => return Err(error.into()),
                Ok(_) => {}
            }
            let ready = descriptors[1].revents().unwrap_or_else(PollFlags::empty);
            if descriptors[0]
                .revents()
                .is_some_and(|flags| !flags.is_empty())
            {
                while let Ok(count) = self.context.wake.read(&mut buffer) {
                    if count == 0 {
                        return Ok(());
                    }
                }
            }
            if ready.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR) {
                // A finite read turn keeps cancellation and resize responsive under flood output.
                for _ in 0..16 {
                    match (&*self.pty.master).read(&mut buffer) {
                        Ok(0) => {
                            self.finish()?;
                            break;
                        }
                        Ok(count) => {
                            self.engine.feed(&buffer[..count])?;
                            self.dirty = true;
                            self.collect_replies()?;
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                            self.finish()?;
                            break;
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        }
        self.close_input();
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        self.closed = true;
        self.close_input();
        // Keep the child unreaped until shutdown so its process-group ID cannot be reused.
        // The browser protocol does not expose process exit status.
        self.engine.finish_attached(-1)?;
        self.dirty = true;
        Ok(())
    }
}
impl Drop for Driver {
    fn drop(&mut self) {
        self.context.stopped.store(true, Ordering::Release);
        self.close_input();
        self.context
            .updates
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }
}
