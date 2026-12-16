mod artifacts;
mod journal;
#[cfg(test)]
mod tests;
mod visible;

use crate::{
    Access, Change, Cursor, EndpointId, Error, History, HistoryEntry, InputStatus, MAX_INPUT,
    Request, Response, Result, SessionId, Update, Uuid,
};
use journal::Journal;
use lru::LruCache;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    num::NonZeroUsize,
    process::Command,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use terminal_engine::{
    InputReceipt, Scheduler, SessionOptions,
    attachment::{Attachment, AttachmentRegistry, WriterLease},
    automation::owner::{Handler, Owner, StartError},
    persistence, stream,
};
use tokio::sync::{oneshot, watch};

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
    owner: Owner<Call>,
    controls: Arc<Mutex<Vec<Disconnect>>>,
    changed: watch::Sender<()>,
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
    ValidateArtifact(Attachment),
}

enum Reply {
    Response(Response),
    Pending(Attachment),
    Artifact(Attachment, oneshot::Receiver<Result<Response>>),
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

struct HostOwner {
    scheduler: Scheduler,
    attachments: AttachmentRegistry<Rc<RefCell<Journal>>, ()>,
    connections: HashMap<Uuid, Attached>,
    cells: HashMap<SessionId, (u32, u32)>,
    // Only recent receipt evidence is retained. Never retain raw keystrokes.
    ledger: LruCache<InputKey, InputRecord>,
    fingerprint_key: [u8; 32],
    artifacts: artifacts::Worker,
    recordings: HashSet<SessionId>,
    controls: Arc<Mutex<Vec<Disconnect>>>,
    changed: watch::Sender<()>,
}

impl Host {
    pub fn new(launches: Vec<Launch>) -> Result<Self> {
        Self::new_inner(launches, false)
    }

    /// Opt in to bounded output recordings for all launched sessions.
    /// Output can contain echoed secrets. This never captures raw input.
    pub fn with_recording(launches: Vec<Launch>) -> Result<Self> {
        Self::new_inner(launches, true)
    }

    fn new_inner(launches: Vec<Launch>, recording: bool) -> Result<Self> {
        let controls = Arc::new(Mutex::new(Vec::new()));
        let (changed, _) = watch::channel(());
        let owner_controls = controls.clone();
        let owner_changed = changed.clone();
        let owner = Owner::spawn("terminal-remote-host", move || {
            let mut host = HostOwner {
                scheduler: Scheduler::default(),
                attachments: AttachmentRegistry::new(NonZeroUsize::new(1).unwrap()),
                connections: HashMap::new(),
                cells: HashMap::new(),
                ledger: LruCache::new(NonZeroUsize::new(MAX_LEDGER).unwrap()),
                fingerprint_key: crate::SecretKey::generate().to_bytes(),
                artifacts: artifacts::Worker::default(),
                recordings: HashSet::new(),
                controls: owner_controls,
                changed: owner_changed,
            };
            for launch in launches {
                let cell = (launch.options.cell_width, launch.options.cell_height);
                let id = host
                    .scheduler
                    .spawn_command(launch.options, launch.command)?;
                let journal = Rc::new(RefCell::new(Journal::default()));
                let sink = journal.clone();
                host.scheduler
                    .with_session(id, |session| -> terminal_engine::Result<()> {
                        if let Some(mut options) = launch.history {
                            options.max_output_bytes = options.max_output_bytes.min(1024 * 1024);
                            session.start_document(options)?;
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
                host.cells.insert(id, cell);
            }
            Ok::<_, Error>(host)
        })
        .map_err(|error| match error {
            StartError::Initialize(error) => error,
            other => Error::Disconnected(other.to_string()),
        })?;
        Ok(Self {
            owner,
            controls,
            changed,
        })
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
                let result = receive
                    .await
                    .map_err(|error| Error::Disconnected(error.to_string()))?;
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
        self.controls
            .lock()
            .unwrap()
            .push(Disconnect { connection, reply });
        self.owner.wake_handle().wake();
        let _ = receive.await;
    }
}

impl HostOwner {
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
                if self.attached(connection)? != *expected {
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
            Request::Input { id, bytes } => {
                if !call.access.write {
                    return Err(Error::Denied);
                }
                if bytes.len() > MAX_INPUT {
                    return Err(invalid("input exceeds MAX_INPUT"));
                }
                let key = (call.peer, session, *id);
                let fingerprint = blake3::keyed_hash(&self.fingerprint_key, bytes);
                if let Some(record) = self.ledger.peek(&key) {
                    if record.fingerprint != fingerprint {
                        return Err(invalid("input identifier already names different bytes"));
                    }
                    Response::Input(self.input_status(session, record)?)
                } else {
                    self.writer(connection, call.access)?;
                    let result = self
                        .scheduler
                        .with_session(session, |session| session.send_with_receipt(bytes))
                        .expect("attached session exists")
                        .1
                        .map_err(|error| error.to_string());
                    let record = InputRecord {
                        fingerprint,
                        result,
                    };
                    let status = self.input_status(session, &record);
                    self.ledger.put(key, record);
                    Response::Input(status?)
                }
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
                let (cell_width, cell_height) = self.cells[&session];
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
                return Ok(Reply::Artifact(handle, self.export(session, *kind)?));
            }
            Request::Artifact { id, offset } => {
                if !call.access.history {
                    return Err(Error::Denied);
                }
                return Ok(Reply::Artifact(
                    handle,
                    self.artifacts.range(session, *id, *offset)?,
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
        self.drain_controls();
        let mut dirty = false;
        for session in self.attachments.sessions() {
            let mut journal = self.attachments.state(session).unwrap().borrow_mut();
            dirty |= std::mem::take(&mut journal.dirty);
        }
        if dirty {
            self.changed.send_replace(());
        }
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
