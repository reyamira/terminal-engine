mod artifacts;
mod collaboration;
#[cfg(feature = "delivery-store")]
mod delivery;
mod dispatch;
mod embedded;
mod input;
pub use embedded::EmbeddedHost;
mod journal;
mod mailbox;
mod semantic;
mod sessions;
pub use sessions::HostedSessions;
use sessions::OwnerWake;
mod sync;
#[cfg(test)]
mod tests;
mod visible;

use crate::{
    Access, Change, Cursor, EndpointId, Error, History, HistoryEntry, InputStatus, Request,
    Response, Result, SessionId, Update, Uuid,
};
use journal::Journal;
use lru::LruCache;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    num::NonZeroUsize,
    process::Command,
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use terminal_engine::{
    InputReceipt, Scheduler, SchedulerWake, SessionOptions,
    attachment::{Attachment, AttachmentRegistry, WriterLease},
    automation::owner::{Handler, Owner, OwnerConfig, StartError},
    persistence, stream,
};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

const MAX_LEDGER: usize = 4096;
const MAX_HISTORY_ENTRIES: u32 = 256;
const MAX_HISTORY_BYTES: usize = 8 * 1024 * 1024;
const MAX_CHECKPOINT: usize = 23 * 1024 * 1024;

pub struct Launch {
    pub command: Command,
    pub options: SessionOptions,
    pub history: Option<terminal_engine::document::Options>,
}

/// Local service settings. Recording and history are independent opt-ins.
#[non_exhaustive]
pub struct HostConfig {
    pub owner: OwnerConfig,
    pub recording: bool,
    pub recording_limits: terminal_engine::recording::RetentionLimits,
    /// Per-command budget, in addition to each launch's document limits.
    pub history_output_bytes: usize,
    #[cfg(feature = "history-store")]
    pub archive: Option<terminal_engine::document::Archive>,
    #[cfg(feature = "delivery-store")]
    pub delivery_store: Option<crate::delivery::Store>,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            owner: OwnerConfig::default(),
            recording: false,
            recording_limits: terminal_engine::recording::RetentionLimits::new(
                16384,
                8 * 1024 * 1024,
            ),
            history_output_bytes: 1024 * 1024,
            #[cfg(feature = "history-store")]
            archive: None,
            #[cfg(feature = "delivery-store")]
            delivery_store: None,
        }
    }
}

/// Owns processes independently of their remote attachments.
pub struct Host {
    owner: Mailbox,
    controls: Arc<Mutex<Vec<Disconnect>>>,
    membership: watch::Sender<()>,
    #[cfg(feature = "delivery-store")]
    delivery_store: Option<crate::delivery::Store>,
}

enum Mailbox {
    Standalone(Owner<Call>),
    Embedded {
        config: OwnerConfig,
        sender: mpsc::SyncSender<Call>,
        wake: OwnerWake,
        cancellation: CancellationToken,
    },
}

struct Call {
    connection: Uuid,
    peer: EndpointId,
    access: Access,
    request: HostRequest,
    expected: Option<Attachment>,
    reply: oneshot::Sender<Result<Reply>>,
}

enum HostRequest {
    Remote(Request),
    Images(crate::images::Plan),
    ValidateArtifact(ArtifactGuard),
    Writer(SessionId),
    RevokeControl(SessionId),
}

enum Reply {
    Response(Response),
    Images(crate::images::Batch),
    Pending(Attachment, watch::Receiver<()>),
    Artifact(ArtifactGuard, oneshot::Receiver<Result<Response>>),
    Writer(Option<Uuid>),
}

struct ArtifactGuard {
    handle: Attachment,
    recording_permission: Option<Uuid>,
}

struct Disconnect {
    connection: Uuid,
    reply: oneshot::Sender<()>,
}

struct Attached {
    handle: Attachment,
    writer: Option<WriterLease>,
    control_expires: Option<u64>,
}

struct InputRecord {
    fingerprint: blake3::Hash,
    result: std::result::Result<InputReceipt, terminal_engine::Error>,
    #[cfg(feature = "delivery-store")]
    durable: Option<crate::delivery::Record>,
}

type InputKey = (EndpointId, SessionId, Uuid);

struct HostOwner<S = Scheduler> {
    scheduler: S,
    attachments: AttachmentRegistry<Rc<RefCell<Journal>>, ()>,
    connections: HashMap<Uuid, Attached>,
    collaboration: HashMap<SessionId, crate::collaboration::Room>,
    // Only recent receipt evidence is retained. Never retain raw keystrokes.
    ledger: LruCache<InputKey, InputRecord>,
    fingerprint_key: [u8; 32],
    artifacts: artifacts::Worker,
    recordings: HashSet<SessionId>,
    controls: Arc<Mutex<Vec<Disconnect>>>,
    membership: watch::Sender<()>,
    subscriptions: HashMap<SessionId, stream::Subscription>,
    // None preserves standalone capture ownership. Embedded capture needs consent.
    recording_exports: Option<HashMap<SessionId, Uuid>>,
    #[cfg(feature = "delivery-store")]
    delivery: Option<delivery::Delivery>,
    #[cfg(feature = "delivery-store")]
    generations: HashMap<SessionId, Uuid>,
}

impl Host {
    /// Local mailbox admission and dispatch budgets, never peer-selected.
    pub fn owner_config(&self) -> OwnerConfig {
        match &self.owner {
            Mailbox::Standalone(owner) => owner.config(),
            Mailbox::Embedded { config, .. } => *config,
        }
    }

    pub fn new(launches: Vec<Launch>) -> Result<Self> {
        Self::with_config(launches, HostConfig::default())
    }

    /// Opt in to bounded semantic evidence before launched processes produce output.
    /// Reports can contain sensitive child metadata. This never grants peer history access.
    pub fn with_semantic_history(mut launches: Vec<Launch>, capacity: usize) -> Result<Self> {
        for launch in &mut launches {
            launch.options.intelligence_retention.timeline_capacity = capacity;
        }
        Self::new(launches)
    }

    /// Opt in to bounded output recordings for all launched sessions.
    /// Output can contain echoed secrets. This never captures raw input.
    pub fn with_recording(launches: Vec<Launch>) -> Result<Self> {
        Self::with_config(
            launches,
            HostConfig {
                recording: true,
                ..Default::default()
            },
        )
    }

    /// Persist only the launches that explicitly enable command history.
    /// Retain the archive handle to check `status` and `flush` after shutdown.
    /// Archived data never enters the new live session or its peer-facing history.
    #[cfg(feature = "history-store")]
    pub fn with_archive(
        launches: Vec<Launch>,
        recording: bool,
        archive: terminal_engine::document::Archive,
    ) -> Result<Self> {
        Self::with_config(
            launches,
            HostConfig {
                recording,
                archive: Some(archive),
                ..Default::default()
            },
        )
    }

    /// Journal delivery evidence without recording input. Open the store off-owner.
    /// Keep a cloned store to retrieve historical evidence after restart.
    #[cfg(feature = "delivery-store")]
    pub fn with_delivery(
        launches: Vec<Launch>,
        recording: bool,
        store: crate::delivery::Store,
    ) -> Result<Self> {
        Self::with_config(
            launches,
            HostConfig {
                recording,
                delivery_store: Some(store),
                ..Default::default()
            },
        )
    }

    /// Enable independent history archival and delivery evidence.
    #[cfg(all(feature = "history-store", feature = "delivery-store"))]
    pub fn with_archive_and_delivery(
        launches: Vec<Launch>,
        recording: bool,
        archive: terminal_engine::document::Archive,
        store: crate::delivery::Store,
    ) -> Result<Self> {
        Self::with_config(
            launches,
            HostConfig {
                recording,
                archive: Some(archive),
                delivery_store: Some(store),
                ..Default::default()
            },
        )
    }

    /// Private owner evidence, never exposed through a peer's file service.
    #[cfg(feature = "delivery-store")]
    pub fn delivery_store(&self) -> Option<&crate::delivery::Store> {
        self.delivery_store.as_ref()
    }

    /// Start a scheduler with explicit local admission and capture budgets.
    pub fn with_config(launches: Vec<Launch>, config: HostConfig) -> Result<Self> {
        // A page must fit at least one entry after worst-case JSON string escaping.
        if config.history_output_bytes > (MAX_HISTORY_BYTES - 256) / 6 {
            return Err(invalid("command output cannot fit in a history page"));
        }
        #[cfg(feature = "delivery-store")]
        let delivery_store = config.delivery_store;
        let controls = Arc::new(Mutex::new(Vec::new()));
        let (membership, _) = watch::channel(());
        let owner_membership = membership.clone();
        let owner_controls = controls.clone();
        #[cfg(feature = "delivery-store")]
        let owner_store = delivery_store.clone();
        let owner = Owner::spawn_with_config("terminal-remote-host", config.owner, move || {
            let mut host =
                HostOwner::new(Scheduler::default(), owner_controls, owner_membership, None);
            #[cfg(feature = "delivery-store")]
            if let Some(store) = owner_store {
                let wake = OwnerWake::Scheduler(host.scheduler.wake_handle());
                host.enable_delivery(store, wake)?;
            }
            for launch in launches {
                let id = host
                    .scheduler
                    .spawn_command(launch.options, launch.command)?;
                let journal = Rc::new(RefCell::new(Journal::default()));
                let sink = journal.clone();
                host.scheduler
                    .with_session(id, |session| -> terminal_engine::Result<()> {
                        if let Some(mut options) = launch.history {
                            options.max_output_bytes =
                                options.max_output_bytes.min(config.history_output_bytes);
                            #[cfg(feature = "history-store")]
                            if let Some(archive) = &config.archive {
                                session.start_archived_document(options, archive)?;
                            } else {
                                session.start_document(options)?;
                            }
                            #[cfg(not(feature = "history-store"))]
                            session.start_document(options)?;
                        }
                        if config.recording {
                            session.start_recording_with_limits(
                                terminal_engine::recording::Options::default(),
                                config.recording_limits,
                            )?;
                        }
                        session.start_stream_with_images(
                            stream::Options::default(),
                            move |event: stream::Event<'_>| {
                                sink.borrow_mut().event(event);
                                Ok(())
                            },
                        )
                    })
                    .expect("new session exists")
                    .1?;
                host.attachments.insert(id, journal);
                #[cfg(feature = "delivery-store")]
                host.generations.insert(id, Uuid::new_v4());
            }
            Ok::<_, Error>(host)
        })
        .map_err(|error| match error {
            StartError::Initialize(error) => error,
            other => Error::Disconnected(other.to_string()),
        })?;
        Ok(Self {
            owner: Mailbox::Standalone(owner),
            controls,
            membership,
            #[cfg(feature = "delivery-store")]
            delivery_store,
        })
    }

    /// Watch changes to the shared session set, not terminal output or attachments.
    /// Subscribe before listing sessions, then refresh the list after each change.
    pub fn membership(&self) -> watch::Receiver<()> {
        self.membership.subscribe()
    }

    pub(crate) async fn sessions(&self, peer: EndpointId) -> Result<Vec<SessionId>> {
        match self
            .call(Uuid::new_v4(), peer, Access::READ_ONLY, Request::List)
            .await?
        {
            Response::Sessions(ids) => Ok(ids),
            _ => unreachable!("host list returns sessions"),
        }
    }
}

impl<S> HostOwner<S> {
    fn new(
        scheduler: S,
        controls: Arc<Mutex<Vec<Disconnect>>>,
        membership: watch::Sender<()>,
        recording_exports: Option<HashMap<SessionId, Uuid>>,
    ) -> Self {
        Self {
            scheduler,
            attachments: AttachmentRegistry::new(NonZeroUsize::new(1).unwrap()),
            connections: HashMap::new(),
            collaboration: HashMap::new(),
            ledger: LruCache::new(NonZeroUsize::new(MAX_LEDGER).unwrap()),
            fingerprint_key: crate::SecretKey::generate().to_bytes(),
            artifacts: artifacts::Worker::default(),
            recordings: HashSet::new(),
            controls,
            membership,
            subscriptions: HashMap::new(),
            recording_exports,
            #[cfg(feature = "delivery-store")]
            delivery: None,
            #[cfg(feature = "delivery-store")]
            generations: HashMap::new(),
        }
    }

    fn notify(&self, session: SessionId) {
        if let Some(journal) = self.attachments.state(session) {
            let journal = journal.borrow();
            journal.changed.send_replace(());
            journal.semantic_changed.send_replace(());
        }
    }
}

impl Handler for HostOwner {
    type Request = Call;
    fn scheduler(&mut self) -> &mut Scheduler {
        &mut self.scheduler
    }
    fn request(&mut self, call: Call) {
        HostOwner::request(self, call);
    }
    fn poll(&mut self, _: &[terminal_engine::SessionUpdate]) -> Option<Instant> {
        self.publish_changes();
        None
    }
    fn stopped(&mut self) {
        self.drain_controls();
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
fn remote(error: impl std::fmt::Display) -> Error {
    Error::Remote(error.to_string())
}
