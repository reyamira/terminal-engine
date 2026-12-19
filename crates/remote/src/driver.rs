//! Event-driven remote attachment with a UI-owned replica.
//!
//! Call `service` after the wake callback. Neither queue admission nor Drop waits
//! for network I/O. Reconnect is explicit, read-only, and never replays input.
//!
//! ```no_run
//! # async fn attach(config: terminal_engine_remote::driver::DriverConfig) -> std::io::Result<()> {
//! use std::sync::Arc;
//! use terminal_engine_remote::driver::{Driver, DriverInput};
//! // Replace this callback with an event-loop proxy or another notification.
//! let wake = Arc::new(|| {});
//! let mut driver = Driver::spawn(config, wake)?;
//! // In the UI's wake handler, apply queued updates and rebind views on Full.
//! let outcome = driver.service();
//! if driver.is_writer() {
//!     let id = driver.input(DriverInput::Bytes(b"hello".to_vec()));
//!     // Retain successful IDs; admission does not prove delivery.
//! }
//! for pending in driver.status().pending {
//!     let _ = driver.receipt(pending.id); // Unknown never permits replay.
//! }
//! let completion = driver.shutdown_handle();
//! driver.detach(); // Also performed by Drop; never waits on the UI thread.
//! drop(driver);
//! completion.wait().await; // Wait outside the UI event handler, if needed.
//! # Ok(()) }
//! ```

mod worker;

use crate::{
    Cursor, EndpointAddr, Error, InputStatus, Network, Replica, SecretKey, SessionId, SyncOutcome,
    Update, Uuid,
    target::{LeaseState, Target, TargetControl},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, watch};

const COMMAND_CAPACITY: usize = 32;
const UPDATE_CAPACITY: usize = 2;
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(1);

/// A reusable source. Credentials never appear in driver status or errors.
#[derive(Clone)]
pub enum DriverTarget {
    Direct {
        network: Network,
        address: EndpointAddr,
    },
    #[cfg(feature = "device")]
    Device {
        address: EndpointAddr,
        key: SecretKey,
        host: crate::EndpointId,
    },
    Local {
        host: Arc<crate::Host>,
        access: crate::Access,
        key: SecretKey,
    },
}

impl DriverTarget {
    async fn connect(&self) -> crate::Result<Target> {
        match self {
            Self::Direct { network, address } => {
                Target::remote(network.clone(), address.clone()).await
            }
            #[cfg(feature = "device")]
            Self::Device { address, key, host } => Ok(Target::device(
                Arc::new(crate::device::DeviceClient::new(address.clone(), key.clone()).await?),
                *host,
            )),
            Self::Local { host, access, key } => Ok(Target::local_as(host.clone(), *access, key)),
        }
    }
}

#[non_exhaustive]
pub struct DriverConfig {
    pub target: DriverTarget,
    /// Omit only when the host exposes exactly one session.
    pub session: Option<Uuid>,
    /// The initial claim happens only after the full initial sync.
    pub claim_writer: bool,
}

impl DriverConfig {
    pub fn new(target: DriverTarget) -> Self {
        Self {
            target,
            session: None,
            claim_writer: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected,
    Disconnected,
    Stopped,
}

/// Content-free errors suitable for application UI and logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DriverError {
    #[error("remote access denied; check application and device grants")]
    Denied,
    #[error("remote operation outcome is uncertain; do not resend input")]
    Uncertain,
    #[error("remote service busy or writer lease already held")]
    Busy,
    #[error("remote connection failed; reconnect explicitly")]
    Disconnected,
    #[error("remote engine or checkpoint operation failed")]
    Engine,
    #[error("remote request failed; check peer compatibility and permissions")]
    Request,
    #[error("select a remote session when the host does not expose exactly one")]
    SessionSelection,
    #[error("remote writer authority changed; command was not sent")]
    AuthorityChanged,
    #[error("requested remote session is not available")]
    SessionUnavailable,
    #[error("remote attachment is not synchronized")]
    NotReady,
    #[error("remote session is read-only; claim the writer lease first")]
    ReadOnly,
    #[error("remote command queue is full; command was not queued")]
    QueueFull,
    #[error("remote worker stopped; command was not queued")]
    Stopped,
    #[error("remote input exceeds MAX_INPUT")]
    InputTooLarge,
    #[error("invalid remote terminal dimensions")]
    Dimensions,
}

impl From<Error> for DriverError {
    fn from(error: Error) -> Self {
        match error {
            Error::Denied => Self::Denied,
            Error::Uncertain(_) => Self::Uncertain,
            Error::Busy | Error::WriterOwned => Self::Busy,
            Error::Disconnected(_) | Error::Io(_) => Self::Disconnected,
            Error::Engine(_) | Error::Persistence(_) => Self::Engine,
            _ => Self::Request,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputState {
    Queued,
    InFlight,
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingInput {
    pub id: Uuid,
    pub state: InputState,
}

#[derive(Clone, Debug)]
pub struct DriverStatus {
    pub connection: ConnectionState,
    pub lease: LeaseState,
    /// Invalidates approval tokens across claims, releases and reconnects.
    pub authority_generation: u64,
    pub error: Option<DriverError>,
    /// Bounded outstanding delivery evidence; lease changes never erase it.
    pub pending: Vec<PendingInput>,
    pub last_receipt: Option<(Uuid, InputStatus)>,
}

impl Default for DriverStatus {
    fn default() -> Self {
        Self {
            connection: ConnectionState::Connecting,
            lease: LeaseState::Unclaimed,
            authority_generation: 0,
            error: None,
            pending: Vec::new(),
            last_receipt: None,
        }
    }
}

pub enum DriverInput {
    Bytes(Vec<u8>),
    Key(terminal_engine::KeyInput),
    /// Explicitly approved bytes and the bracketed mode used for that approval.
    Paste {
        bytes: Vec<u8>,
        bracketed: bool,
    },
    Mouse(terminal_engine::MouseInput),
    Focus(bool),
}

impl From<terminal_engine::interaction::RemoteInteractionIntent> for DriverInput {
    fn from(intent: terminal_engine::interaction::RemoteInteractionIntent) -> Self {
        use terminal_engine::{
            KeyAction, KeyInput, PhysicalKey, interaction::RemoteInteractionIntent,
        };
        match intent {
            RemoteInteractionIntent::Keyboard(event) => Self::Key(event),
            RemoteInteractionIntent::CommitText(text) => Self::Key(KeyInput {
                action: KeyAction::Press,
                physical_key: PhysicalKey::Unidentified,
                modifiers: 0,
                consumed_modifiers: 0,
                unshifted_codepoint: None,
                text,
                composing: false,
            }),
            RemoteInteractionIntent::Paste { bytes, bracketed } => Self::Paste { bytes, bracketed },
            RemoteInteractionIntent::Mouse(event) => Self::Mouse(event),
            RemoteInteractionIntent::Focus(focused) => Self::Focus(focused),
        }
    }
}

enum Command {
    Input(Uuid, u64, DriverInput),
    Resize(u64, u32, u32),
    Claim,
    Release,
    Reconnect,
    Receipt(Uuid),
}

struct Transfer {
    update: Update,
    applied: Option<tokio::sync::oneshot::Sender<bool>>,
}

struct Wake {
    queued: AtomicBool,
    callback: Arc<dyn Fn() + Send + Sync>,
}
impl Wake {
    fn notify(&self) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            (self.callback)();
        }
    }
}

/// Completion can be retained while the UI drops its attachment immediately.
#[derive(Clone)]
pub struct Shutdown {
    stopped: watch::Receiver<bool>,
}
impl Shutdown {
    pub async fn wait(mut self) {
        while !*self.stopped.borrow_and_update() {
            if self.stopped.changed().await.is_err() {
                break;
            }
        }
    }
}

pub struct Driver {
    replica: Replica,
    synchronized: bool,
    commands: mpsc::Sender<Command>,
    updates: mpsc::Receiver<Transfer>,
    stop: watch::Sender<bool>,
    shutdown: Shutdown,
    status: Arc<Mutex<DriverStatus>>,
    wake: Arc<Wake>,
}

impl Driver {
    /// Own a small Tokio runtime on a managed background thread.
    pub fn spawn(config: DriverConfig, wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (driver, worker) = Self::channels(config, wake);
        std::thread::Builder::new()
            .name("terminal-remote".into())
            .spawn(move || {
                runtime.block_on(worker.run());
                runtime.shutdown_timeout(Duration::from_millis(100));
            })?;
        Ok(driver)
    }

    /// The caller must keep this runtime alive until shutdown completes.
    pub fn spawn_on(
        config: DriverConfig,
        wake: Arc<dyn Fn() + Send + Sync>,
        runtime: &tokio::runtime::Handle,
    ) -> Self {
        let (driver, worker) = Self::channels(config, wake);
        runtime.spawn(worker.run());
        driver
    }

    fn channels(
        config: DriverConfig,
        callback: Arc<dyn Fn() + Send + Sync>,
    ) -> (Self, worker::Worker) {
        let (commands, incoming) = mpsc::channel(COMMAND_CAPACITY);
        let (outgoing, updates) = mpsc::channel(UPDATE_CAPACITY);
        let (stop, cancellation) = watch::channel(false);
        let (stopped, completion) = watch::channel(false);
        let wake = Arc::new(Wake {
            queued: AtomicBool::new(false),
            callback,
        });
        let status = Arc::new(Mutex::new(DriverStatus::default()));
        let worker = worker::Worker {
            config,
            commands: incoming,
            updates: outgoing,
            stop: cancellation,
            stopped,
            wake: wake.clone(),
            status: status.clone(),
        };
        (
            Self {
                replica: Replica::new(),
                synchronized: false,
                commands,
                updates,
                stop,
                shutdown: Shutdown {
                    stopped: completion,
                },
                status,
                wake,
            },
            worker,
        )
    }

    /// Apply at most the bounded transfer capacity on the UI thread.
    /// `Full` requires rebinding session-derived views, even at the same cursor.
    pub fn service(&mut self) -> Result<SyncOutcome, DriverError> {
        self.wake.queued.store(false, Ordering::Release);
        let mut outcome = SyncOutcome::Unchanged;
        let mut failed = None;
        for _ in 0..UPDATE_CAPACITY {
            let Ok(transfer) = self.updates.try_recv() else {
                break;
            };
            let result = self.replica.apply(transfer.update);
            if let Some(applied) = transfer.applied {
                let _ = applied.send(result.is_ok());
            }
            match result {
                Ok(SyncOutcome::Full) => {
                    self.synchronized = true;
                    outcome = SyncOutcome::Full;
                }
                Ok(SyncOutcome::Delta) if outcome != SyncOutcome::Full => {
                    outcome = SyncOutcome::Delta
                }
                Ok(_) => {}
                Err(error) => {
                    let error = DriverError::from(error);
                    self.synchronized = false;
                    self.status.lock().unwrap().error = Some(error);
                    failed = Some(error);
                }
            }
        }
        if !self.updates.is_empty() {
            self.wake.notify();
        }
        failed.map_or(Ok(outcome), Err)
    }

    pub fn replica(&self) -> &Replica {
        &self.replica
    }
    pub fn status(&self) -> DriverStatus {
        self.status.lock().unwrap().clone()
    }
    pub fn finished(&self) -> bool {
        self.replica.is_complete()
    }
    pub fn input_authority(&self) -> Option<u64> {
        let status = self.status.lock().unwrap();
        (self.synchronized
            && !self.finished()
            && status.connection == ConnectionState::Connected
            && status.lease == LeaseState::Held
            && !*self.stop.borrow())
        .then_some(status.authority_generation)
    }
    pub fn is_writer(&self) -> bool {
        self.input_authority().is_some()
    }

    /// A returned UUID proves queue admission only. Never resubmit it as input.
    pub fn input(&self, input: DriverInput) -> Result<Uuid, DriverError> {
        let size = match &input {
            DriverInput::Bytes(bytes) | DriverInput::Paste { bytes, .. } => bytes.len(),
            DriverInput::Key(key) => key.text.len(),
            _ => 0,
        };
        if size > crate::MAX_INPUT {
            return Err(DriverError::InputTooLarge);
        }
        let authority = self.input_authority().ok_or(DriverError::ReadOnly)?;
        let mut status = self.status.lock().unwrap();
        if status.authority_generation != authority
            || status.lease != LeaseState::Held
            || status.connection != ConnectionState::Connected
        {
            return Err(DriverError::ReadOnly);
        }
        if status.pending.len() >= COMMAND_CAPACITY {
            return Err(DriverError::QueueFull);
        }
        let id = Uuid::new_v4();
        self.queue(Command::Input(id, authority, input))?;
        status.pending.push(PendingInput {
            id,
            state: InputState::Queued,
        });
        Ok(id)
    }
    pub fn resize(&self, columns: u32, rows: u32) -> Result<(), DriverError> {
        let Some(authority) = self.input_authority() else {
            return Ok(());
        };
        if columns == 0 || rows == 0 || columns > u16::MAX as u32 || rows > u16::MAX as u32 {
            return Err(DriverError::Dimensions);
        }
        self.queue(Command::Resize(authority, columns, rows))
    }
    pub fn claim(&self) -> Result<(), DriverError> {
        self.queue(Command::Claim)
    }
    pub fn release(&self) -> Result<(), DriverError> {
        self.queue(Command::Release)
    }
    /// Reattach read-only. Outstanding UUID evidence survives this operation.
    pub fn reconnect(&self) -> Result<(), DriverError> {
        self.queue(Command::Reconnect)
    }
    pub fn receipt(&self, id: Uuid) -> Result<(), DriverError> {
        self.queue(Command::Receipt(id))
    }
    pub fn shutdown_handle(&self) -> Shutdown {
        self.shutdown.clone()
    }
    pub fn detach(&mut self) {
        self.stop.send_replace(true);
    }
    pub async fn shutdown(&mut self) {
        self.detach();
        self.shutdown.clone().wait().await;
    }
    fn queue(&self, command: Command) -> Result<(), DriverError> {
        if *self.stop.borrow() {
            return Err(DriverError::Stopped);
        }
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => DriverError::QueueFull,
                mpsc::error::TrySendError::Closed(_) => DriverError::Stopped,
            })
    }
}
impl Drop for Driver {
    fn drop(&mut self) {
        self.detach();
    }
}
