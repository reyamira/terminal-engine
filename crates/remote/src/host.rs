mod artifacts;
mod embedded;
mod input;
pub use embedded::EmbeddedHost;
mod journal;
mod sessions;
pub use sessions::HostedSessions;
use sessions::OwnerWake;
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
    automation::owner::{Handler, Owner, StartError},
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

/// Owns processes independently of their remote attachments.
pub struct Host {
    owner: Mailbox,
    controls: Arc<Mutex<Vec<Disconnect>>>,
    changed: watch::Sender<()>,
    membership: watch::Sender<()>,
}

enum Mailbox {
    Standalone(Owner<Call>),
    Embedded {
        sender: mpsc::SyncSender<Call>,
        wake: OwnerWake,
        cancellation: CancellationToken,
    },
}

impl Mailbox {
    fn send(&self, call: Call) -> std::result::Result<(), mpsc::TrySendError<Call>> {
        match self {
            Self::Standalone(owner) => owner.send(call),
            Self::Embedded {
                sender,
                wake,
                cancellation,
            } => {
                if cancellation.is_cancelled() {
                    return Err(mpsc::TrySendError::Disconnected(call));
                }
                sender.try_send(call)?;
                wake.wake();
                Ok(())
            }
        }
    }

    fn wake(&self) {
        match self {
            Self::Standalone(owner) => owner.wake_handle().wake(),
            Self::Embedded { wake, .. } => wake.wake(),
        };
    }

    fn stopped(&self) -> bool {
        matches!(self, Self::Embedded { cancellation, .. } if cancellation.is_cancelled())
    }

    async fn cancelled(&self) {
        match self {
            Self::Standalone(_) => std::future::pending().await,
            Self::Embedded { cancellation, .. } => cancellation.cancelled().await,
        }
    }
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
    ValidateArtifact(ArtifactGuard),
}

enum Reply {
    Response(Response),
    Pending(Attachment),
    Artifact(ArtifactGuard, oneshot::Receiver<Result<Response>>),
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
}

struct InputRecord {
    fingerprint: blake3::Hash,
    result: std::result::Result<InputReceipt, String>,
}

type InputKey = (EndpointId, SessionId, Uuid);

struct HostOwner<S = Scheduler> {
    scheduler: S,
    attachments: AttachmentRegistry<Rc<RefCell<Journal>>, ()>,
    connections: HashMap<Uuid, Attached>,
    // Only recent receipt evidence is retained. Never retain raw keystrokes.
    ledger: LruCache<InputKey, InputRecord>,
    fingerprint_key: [u8; 32],
    artifacts: artifacts::Worker,
    recordings: HashSet<SessionId>,
    controls: Arc<Mutex<Vec<Disconnect>>>,
    changed: watch::Sender<()>,
    membership: watch::Sender<()>,
    subscriptions: HashMap<SessionId, stream::Subscription>,
    // None preserves standalone capture ownership. Embedded capture needs consent.
    recording_exports: Option<HashMap<SessionId, Uuid>>,
}

impl Host {
    pub fn new(launches: Vec<Launch>) -> Result<Self> {
        Self::new_inner(launches, false, terminal_engine::Session::start_document)
    }

    /// Opt in to bounded output recordings for all launched sessions.
    /// Output can contain echoed secrets. This never captures raw input.
    pub fn with_recording(launches: Vec<Launch>) -> Result<Self> {
        Self::new_inner(launches, true, terminal_engine::Session::start_document)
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
        Self::new_inner(launches, recording, move |session, options| {
            session.start_archived_document(options, &archive)
        })
    }

    fn new_inner(
        launches: Vec<Launch>,
        recording: bool,
        start_history: impl Fn(
            &mut terminal_engine::Session,
            terminal_engine::document::Options,
        ) -> terminal_engine::Result<()>
        + Send
        + 'static,
    ) -> Result<Self> {
        let controls = Arc::new(Mutex::new(Vec::new()));
        let (changed, _) = watch::channel(());
        let (membership, _) = watch::channel(());
        let owner_membership = membership.clone();
        let owner_controls = controls.clone();
        let owner_changed = changed.clone();
        let owner = Owner::spawn("terminal-remote-host", move || {
            let mut host = HostOwner {
                scheduler: Scheduler::default(),
                attachments: AttachmentRegistry::new(NonZeroUsize::new(1).unwrap()),
                connections: HashMap::new(),
                ledger: LruCache::new(NonZeroUsize::new(MAX_LEDGER).unwrap()),
                fingerprint_key: crate::SecretKey::generate().to_bytes(),
                artifacts: artifacts::Worker::default(),
                recordings: HashSet::new(),
                controls: owner_controls,
                changed: owner_changed,
                membership: owner_membership,
                subscriptions: HashMap::new(),
                recording_exports: None,
            };
            for launch in launches {
                let id = host
                    .scheduler
                    .spawn_command(launch.options, launch.command)?;
                let journal = Rc::new(RefCell::new(Journal::default()));
                let sink = journal.clone();
                host.scheduler
                    .with_session(id, |session| -> terminal_engine::Result<()> {
                        if let Some(mut options) = launch.history {
                            options.max_output_bytes = options.max_output_bytes.min(1024 * 1024);
                            start_history(session, options)?;
                        }
                        if recording {
                            session.start_recording_with_limits(
                                terminal_engine::recording::Options::default(),
                                terminal_engine::recording::RetentionLimits {
                                    max_events: 16384,
                                    max_heap_bytes: 8 * 1024 * 1024,
                                },
                            )?;
                        }
                        session.start_stream(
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
            changed,
            membership,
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

    pub(crate) async fn call(
        &self,
        connection: Uuid,
        peer: EndpointId,
        access: Access,
        request: Request,
    ) -> Result<Response> {
        let visible_only = matches!(&request, Request::View { .. } | Request::ViewWatch { .. });
        if let Request::Watch { since } | Request::ViewWatch { since } = request {
            // Subscribe before checking owner state. A watch owns no pending owner request.
            let mut changed = self.changed.subscribe();
            let mut expected = None;
            loop {
                changed.borrow_and_update();
                match self
                    .ask(
                        connection,
                        peer,
                        access,
                        HostRequest::Remote(if visible_only {
                            Request::ViewWatch { since }
                        } else {
                            Request::Watch { since }
                        }),
                        expected,
                    )
                    .await?
                {
                    Reply::Response(response) => return Ok(response),
                    Reply::Pending(handle) => expected = Some(handle),
                    Reply::Artifact(..) => unreachable!("watch cannot start artifact work"),
                }
                changed
                    .changed()
                    .await
                    .map_err(|error| Error::Disconnected(error.to_string()))?;
            }
        }
        match self
            .ask(connection, peer, access, HostRequest::Remote(request), None)
            .await?
        {
            Reply::Response(response) => Ok(response),
            Reply::Pending(_) => unreachable!("only watch can wait"),
            Reply::Artifact(handle, receive) => {
                let result = tokio::select! {
                    result = receive => result.map_err(|error| Error::Disconnected(error.to_string()))?,
                    () = self.owner.cancelled() => return Err(Error::Disconnected("host stopped".into())),
                };
                // Revoke in-flight results when the attachment changes or disconnects.
                self.ask(
                    connection,
                    peer,
                    access,
                    HostRequest::ValidateArtifact(handle),
                    None,
                )
                .await?;
                result
            }
        }
    }

    async fn ask(
        &self,
        connection: Uuid,
        peer: EndpointId,
        access: Access,
        request: HostRequest,
        expected: Option<Attachment>,
    ) -> Result<Reply> {
        let (reply, receive) = oneshot::channel();
        self.owner
            .send(Call {
                connection,
                peer,
                access,
                request,
                expected,
                reply,
            })
            .map_err(|error| match error {
                std::sync::mpsc::TrySendError::Full(_) => Error::Busy,
                std::sync::mpsc::TrySendError::Disconnected(_) => {
                    Error::Disconnected("host stopped".into())
                }
            })?;
        receive
            .await
            .map_err(|error| Error::Disconnected(error.to_string()))?
    }

    pub(crate) async fn disconnect(&self, connection: Uuid) {
        // Cleanup cannot be rejected by a full request mailbox.
        let (reply, receive) = oneshot::channel();
        {
            let mut controls = self.controls.lock().unwrap();
            if self.owner.stopped() {
                return;
            }
            controls.push(Disconnect { connection, reply });
        }
        self.owner.wake();
        let _ = receive.await;
    }
}

impl<S: HostedSessions> HostOwner<S> {
    fn recording_permission(&self, session: SessionId) -> Option<Uuid> {
        self.recording_exports
            .as_ref()
            .and_then(|allowed| allowed.get(&session))
            .copied()
    }

    fn recording_allowed(&self, session: SessionId) -> bool {
        self.recording_exports.is_none() || self.recording_permission(session).is_some()
    }

    fn artifact_guard(&self, handle: Attachment) -> ArtifactGuard {
        ArtifactGuard {
            handle,
            recording_permission: self.recording_permission(handle.session_id()),
        }
    }
    fn drain_controls(&mut self) {
        let controls = std::mem::take(&mut *self.controls.lock().unwrap());
        for control in controls {
            if let Some(attached) = self.connections.remove(&control.connection) {
                let _ = self.attachments.disconnect(&attached.handle);
                self.changed.send_replace(());
            }
            let _ = control.reply.send(());
        }
    }

    fn attached(&self, connection: Uuid) -> Result<Attachment> {
        let attached = self
            .connections
            .get(&connection)
            .ok_or_else(|| invalid("attach a session first"))?;
        self.attachments
            .validate(&attached.handle)
            .map_err(remote)?;
        Ok(attached.handle)
    }

    fn writer(&self, connection: Uuid, access: Access) -> Result<SessionId> {
        if !access.write {
            return Err(Error::Denied);
        }
        let attached = self
            .connections
            .get(&connection)
            .ok_or_else(|| invalid("attach a session first"))?;
        let writer = attached
            .writer
            .as_ref()
            .ok_or_else(|| invalid("claim input first"))?;
        self.attachments.validate_writer(writer).map_err(remote)
    }

    fn dispatch(&mut self, call: &mut Call) -> Result<Reply> {
        let connection = call.connection;
        let request = match &mut call.request {
            HostRequest::ValidateArtifact(expected) => {
                if !call.access.history {
                    return Err(Error::Denied);
                }
                if self.attached(connection)? != expected.handle
                    || self.recording_permission(expected.handle.session_id())
                        != expected.recording_permission
                {
                    return Err(invalid("attachment changed during artifact work"));
                }
                return Ok(Reply::Response(Response::Ok));
            }
            HostRequest::Remote(request) => request,
        };
        match &*request {
            Request::List => {
                return Ok(Reply::Response(Response::Sessions(
                    self.attachments.sessions().collect(),
                )));
            }
            Request::Attach { session } => {
                // Validate the replacement before revoking the current attachment.
                if self.attachments.state(*session).is_none() {
                    return Err(invalid("unknown session"));
                }
                if self
                    .connections
                    .get(&connection)
                    .is_none_or(|attached| attached.handle.session_id() != *session)
                {
                    if let Some(previous) = self.connections.remove(&connection) {
                        self.attachments
                            .disconnect(&previous.handle)
                            .map_err(remote)?;
                    }
                    let handle = self.attachments.attach(*session).map_err(remote)?;
                    self.connections.insert(
                        connection,
                        Attached {
                            handle,
                            writer: None,
                        },
                    );
                    self.changed.send_replace(());
                }
                return Ok(Reply::Response(Response::Attached(*session)));
            }
            Request::Download { .. } | Request::Upload { .. } => {
                return Err(invalid("file request requires the file service"));
            }
            _ => {}
        }
        let handle = self.attached(connection)?;
        let session = handle.session_id();
        let visible_only = matches!(&*request, Request::View { .. } | Request::ViewWatch { .. });
        let response = match request {
            Request::Claim => {
                if !call.access.write {
                    return Err(Error::Denied);
                }
                let lease = self.attachments.claim_writer(&handle).map_err(remote)?;
                self.connections.get_mut(&connection).unwrap().writer = Some(lease);
                Response::Ok
            }
            Request::Release => {
                if !call.access.write {
                    return Err(Error::Denied);
                }
                if let Some(writer) = self.connections.get(&connection).unwrap().writer {
                    self.attachments.release_writer(&writer).map_err(remote)?;
                    self.connections.get_mut(&connection).unwrap().writer = None;
                }
                Response::Ok
            }
            Request::Sync { since } | Request::View { since } => {
                Response::Update(if visible_only {
                    self.visible_sync(session)?
                } else {
                    self.sync(session, *since)?
                })
            }
            Request::Watch { since } | Request::ViewWatch { since } => {
                if call.expected.is_some_and(|expected| expected != handle) {
                    return Err(invalid("attachment changed during watch"));
                }
                let journal = self.attachments.state(session).unwrap().borrow();
                let sequence = if visible_only {
                    journal.sequence | journal::PROJECTED_SEQUENCE
                } else {
                    journal.sequence
                };
                if since.session == session && since.sequence == sequence {
                    return Ok(Reply::Pending(handle));
                }
                drop(journal);
                Response::Update(if visible_only {
                    self.visible_sync(session)?
                } else {
                    self.sync(session, Some(*since))?
                })
            }
            Request::Input { .. } | Request::Key { .. } => {
                self.submit_input(connection, call.peer, call.access, session, request)?
            }
            Request::Receipt { id } => {
                if !call.access.write {
                    return Err(Error::Denied);
                }
                let status = self
                    .ledger
                    .peek(&(call.peer, session, *id))
                    .map(|record| self.input_status(session, record))
                    .transpose()?
                    .unwrap_or(InputStatus::Unknown);
                Response::Input(status)
            }
            Request::Resize { columns, rows } => {
                self.writer(connection, call.access)?;
                let info = self
                    .scheduler
                    .session(session)
                    .expect("attached session exists")
                    .info();
                let (cell_width, cell_height) = (info.cell_width, info.cell_height);
                self.scheduler
                    .with_session(session, |session| {
                        session.resize(*columns, *rows, cell_width, cell_height)
                    })
                    .expect("attached session exists")
                    .1?;
                Response::Ok
            }
            Request::History { after, limit } => {
                if !call.access.history {
                    return Err(Error::Denied);
                }
                Response::History(self.history(session, *after, *limit)?)
            }
            Request::Checkpoint => {
                if !call.access.history {
                    return Err(Error::Denied);
                }
                Response::Checkpoint(self.checkpoint(session)?)
            }
            Request::Export { kind } => {
                if !call.access.history {
                    return Err(Error::Denied);
                }
                return Ok(Reply::Artifact(
                    self.artifact_guard(handle),
                    self.export(session, *kind)?,
                ));
            }
            Request::Artifact { id, offset } => {
                if !call.access.history {
                    return Err(Error::Denied);
                }
                return Ok(Reply::Artifact(
                    self.artifact_guard(handle),
                    self.artifacts
                        .range(session, *id, *offset, self.recording_allowed(session))?,
                ));
            }
            _ => unreachable!("handled above"),
        };
        Ok(Reply::Response(response))
    }

    fn input_status(&self, session: SessionId, record: &InputRecord) -> Result<InputStatus> {
        let receipt = *record
            .result
            .as_ref()
            .map_err(|message| Error::Uncertain(message.clone()))?;
        let delivery = self
            .scheduler
            .session(session)
            .expect("ledger session exists")
            .input_delivery(receipt)?;
        Ok(InputStatus::Accepted { receipt, delivery })
    }

    fn sync(&mut self, session: SessionId, since: Option<Cursor>) -> Result<Update> {
        let journal = self.attachments.state(session).unwrap().clone();
        let (cursor, deltas, exit_code, exited, drained) = {
            let journal = journal.borrow();
            (
                Cursor {
                    session,
                    sequence: journal.sequence,
                },
                journal.deltas(session, since),
                journal.exit_code,
                journal.exited,
                journal.drained,
            )
        };
        let change = match deltas {
            Some(deltas) => Change::Delta(deltas),
            None => Change::Full(self.checkpoint(session)?),
        };
        Ok(Update {
            cursor,
            change,
            exit_code,
            exited,
            drained,
        })
    }

    fn checkpoint(&mut self, session: SessionId) -> Result<Vec<u8>> {
        self.scheduler
            .with_session(session, |session| {
                let timestamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    .min(u128::from(u64::MAX)) as u64;
                let metadata = persistence::Metadata::capture(session, timestamp);
                let mut options = persistence::Options::default();
                options.max_incremental_depth = 0;
                options.limits.max_envelope_bytes = MAX_CHECKPOINT;
                persistence::Checkpoint::capture(session, metadata, None, &options)
                    .map(|checkpoint| checkpoint.into_bytes())
                    .map_err(remote)
            })
            .expect("attached session exists")
            .1
    }

    fn history(&self, session: SessionId, after: Option<u64>, limit: u32) -> Result<History> {
        if limit == 0 || limit > MAX_HISTORY_ENTRIES {
            return Err(invalid("history limit must be 1..=256"));
        }
        let session = self.scheduler.session(session).unwrap();
        let document = session
            .document()
            .ok_or_else(|| invalid("history capture is disabled"))?;
        let mut entries = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for command in document
            .commands()
            .filter(|command| after.is_none_or(|after| command.reference.sequence > after))
        {
            // Reserve JSON's worst-case six-byte escaping plus entry metadata.
            let weight = command
                .output
                .text()
                .map_or(0, str::len)
                .saturating_mul(6)
                .saturating_add(256);
            if entries.len() == limit as usize || bytes + weight > MAX_HISTORY_BYTES {
                if entries.is_empty() {
                    return Err(invalid("history entry exceeds page byte limit"));
                }
                more = true;
                break;
            }
            bytes += weight;
            entries.push(HistoryEntry {
                sequence: command.reference.sequence,
                exit_code: command.exit_code,
                output: command.output.clone(),
            });
        }
        Ok(History {
            entries,
            evicted: document.gaps().evicted_commands,
            more,
        })
    }
}

impl Handler for HostOwner {
    type Request = Call;
    fn scheduler(&mut self) -> &mut Scheduler {
        &mut self.scheduler
    }
    fn request(&mut self, mut call: Call) {
        self.drain_controls();
        if !call.reply.is_closed() {
            let result = self.dispatch(&mut call);
            let _ = call.reply.send(result);
        }
    }
    fn poll(&mut self, _: &[terminal_engine::SessionUpdate]) -> Option<Instant> {
        self.publish_changes();
        None
    }
    fn stopped(&mut self) {
        self.drain_controls();
    }
}

impl<S: HostedSessions> HostOwner<S> {
    fn publish_changes(&mut self) {
        self.drain_controls();
        let removed: Vec<_> = self
            .attachments
            .sessions()
            .filter(|id| {
                self.scheduler
                    .session(*id)
                    .is_none_or(|source| source.id() != *id)
            })
            .collect();
        for id in removed {
            self.unshare(id);
        }
        let mut dirty = false;
        for session in self.attachments.sessions() {
            let mut journal = self.attachments.state(session).unwrap().borrow_mut();
            dirty |= std::mem::take(&mut journal.dirty);
        }
        if dirty {
            self.changed.send_replace(());
        }
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
fn remote(error: impl std::fmt::Display) -> Error {
    Error::Remote(error.to_string())
}
