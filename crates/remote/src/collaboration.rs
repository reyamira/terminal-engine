//! Bounded, host-authoritative collaboration metadata. It never changes terminal contents.

mod coordinator;
pub use coordinator::{Coordinator, InsertError, MAX_ROOMS, Presence};

use crate::{Access, Client, EndpointId, Error, Request, Response, Result, SessionId, Uuid};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use tokio::sync::watch;

pub const MAX_PARTICIPANTS: usize = 128;
pub const MAX_ANNOTATIONS: usize = 64;
pub const MAX_EVENTS: usize = 128;
pub const MAX_TEXT: usize = 1024;
pub const MAX_NAME: usize = 128;
const CURSOR_MISMATCH: &str = "collaboration cursor does not belong to current session state";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub session: SessionId,
    pub incarnation: Uuid,
    pub revision: u64,
}

/// Zero-based visible-grid coordinates, not scrollback or document offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub row: u32,
    pub column: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub start: Point,
    pub end: Point,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    /// Ephemeral connection identity. Reconnect never restores authority or metadata.
    pub id: Uuid,
    /// Authenticated transport identity. A display name is not an identity.
    pub peer: EndpointId,
    pub name: String,
    pub can_control: bool,
    pub cursor: Option<Point>,
    pub selection: Option<Selection>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRequest {
    pub id: Uuid,
    pub participant: Uuid,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Annotation {
    pub id: Uuid,
    pub participant: Uuid,
    pub selection: Selection,
    pub text: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventKind {
    Joined(Uuid),
    Left(Uuid),
    Presence(Uuid),
    ControlRequested(ControlRequest),
    ControlDecided {
        request: Uuid,
        approved: bool,
    },
    WriterChanged(Option<Uuid>),
    AnnotationChanged(Uuid),
    AnnotationRemoved(Uuid),
    /// Only the sender and recipient receive a targeted notification.
    Notification {
        from: Uuid,
        to: Option<Uuid>,
        text: String,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub revision: u64,
    pub kind: EventKind,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub cursor: Cursor,
    pub you: Uuid,
    pub writer: Option<Uuid>,
    pub participants: Vec<Participant>,
    pub requests: Vec<ControlRequest>,
    pub annotations: Vec<Annotation>,
    /// Events after the supplied cursor. Initial snapshots contain no past notifications.
    pub events: Vec<Event>,
    /// Some requested events are no longer retained. Current state remains authoritative.
    pub gap: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Command {
    Presence {
        name: String,
    },
    Cursor {
        point: Option<Point>,
    },
    Selection {
        selection: Option<Selection>,
    },
    RequestControl,
    CancelControl,
    /// Only the current writer can decide. Approval never enlarges a peer's grant.
    DecideControl {
        request: Uuid,
        approve: bool,
    },
    Handoff {
        participant: Uuid,
    },
    Annotate {
        id: Uuid,
        selection: Selection,
        text: String,
    },
    RemoveAnnotation {
        id: Uuid,
    },
    Notify {
        participant: Option<Uuid>,
        text: String,
    },
}

pub(crate) struct Room {
    pub(crate) participants: BTreeMap<Uuid, Participant>,
    pub(crate) requests: BTreeMap<Uuid, ControlRequest>,
    annotations: BTreeMap<Uuid, Annotation>,
    events: VecDeque<Event>,
    revision: u64,
    writer: Option<Uuid>,
    incarnation: Uuid,
    pub(crate) changed: watch::Sender<()>,
}
impl Default for Room {
    fn default() -> Self {
        Self {
            participants: BTreeMap::new(),
            requests: BTreeMap::new(),
            annotations: BTreeMap::new(),
            events: VecDeque::new(),
            revision: 0,
            writer: None,
            incarnation: Uuid::new_v4(),
            changed: watch::channel(()).0,
        }
    }
}
impl Room {
    pub(crate) fn join(&mut self, id: Uuid, peer: EndpointId, access: Access) -> Result<()> {
        if self.participants.len() >= MAX_PARTICIPANTS {
            return Err(Error::Busy);
        }
        self.participants.insert(
            id,
            Participant {
                id,
                peer,
                name: String::new(),
                can_control: access.write,
                cursor: None,
                selection: None,
            },
        );
        self.event(EventKind::Joined(id));
        Ok(())
    }
    pub(crate) fn leave(&mut self, id: Uuid) {
        if self.participants.remove(&id).is_none() {
            return;
        }
        self.requests.retain(|_, request| request.participant != id);
        self.annotations
            .retain(|_, annotation| annotation.participant != id);
        if self.writer == Some(id) {
            self.set_writer(None);
        }
        self.event(EventKind::Left(id));
    }
    fn event(&mut self, kind: EventKind) {
        self.revision += 1;
        if self.events.len() == MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(Event {
            revision: self.revision,
            kind,
        });
        self.changed.send_replace(());
    }
    pub(crate) fn set_writer(&mut self, writer: Option<Uuid>) {
        if self.writer != writer {
            self.writer = writer;
            self.event(EventKind::WriterChanged(writer));
        }
    }
    pub(crate) fn restrict_control(&mut self, id: Uuid, write: bool) {
        let participant = self.participants.get_mut(&id).unwrap();
        if participant.can_control && !write {
            participant.can_control = false;
            self.requests.retain(|_, request| request.participant != id);
            self.event(EventKind::Presence(id));
        }
    }

    pub(crate) fn can_control(&self, id: Uuid) -> bool {
        self.participants.get(&id).is_some_and(|p| p.can_control)
    }
    pub(crate) fn target(&self, actor: Uuid, target: Uuid) -> Result<()> {
        if self.writer != Some(actor) {
            return Err(Error::Denied);
        }
        if !self
            .participants
            .get(&target)
            .is_some_and(|p| p.can_control)
        {
            return Err(Error::Denied);
        }
        Ok(())
    }
    pub(crate) fn decided(&mut self, request: Uuid, approved: bool) {
        self.requests.remove(&request);
        self.event(EventKind::ControlDecided { request, approved });
    }
    pub(crate) fn snapshot(
        &self,
        session: SessionId,
        you: Uuid,
        since: Option<Cursor>,
    ) -> Result<Snapshot> {
        if !self.participants.contains_key(&you) {
            return Err(Error::Denied);
        }
        if since.is_some_and(|c| {
            c.session != session || c.incarnation != self.incarnation || c.revision > self.revision
        }) {
            return Err(Error::Invalid(CURSOR_MISMATCH.into()));
        }
        let gap = since.is_some_and(|c| {
            self.events
                .front()
                .is_some_and(|e| c.revision < e.revision.saturating_sub(1))
        });
        let events = self
            .events
            .iter()
            .filter(|event| {
                since.is_some_and(|c| event.revision > c.revision)
                    && match &event.kind {
                        EventKind::Notification {
                            from, to: Some(to), ..
                        } => *from == you || *to == you,
                        _ => true,
                    }
            })
            .cloned()
            .collect();
        Ok(Snapshot {
            cursor: Cursor {
                session,
                incarnation: self.incarnation,
                revision: self.revision,
            },
            you,
            writer: self.writer,
            participants: self.participants.values().cloned().collect(),
            requests: self.requests.values().cloned().collect(),
            annotations: self.annotations.values().cloned().collect(),
            events,
            gap,
        })
    }
    pub(crate) fn command(
        &mut self,
        actor: Uuid,
        command: &Command,
        columns: u32,
        rows: u32,
    ) -> Result<()> {
        let valid_point = |p: Point| p.row < rows && p.column < columns;
        let valid_selection = |s: Selection| valid_point(s.start) && valid_point(s.end);
        let participant = self.participants.get_mut(&actor).ok_or(Error::Denied)?;
        match command {
            Command::Presence { name } => {
                text(name, MAX_NAME)?;
                if participant.name == *name {
                    return Ok(());
                }
                participant.name.clone_from(name);
                self.event(EventKind::Presence(actor));
            }
            Command::Cursor { point } => {
                if point.is_some_and(|p| !valid_point(p)) {
                    return Err(invalid_coordinates());
                }
                if participant.cursor == *point {
                    return Ok(());
                }
                participant.cursor = *point;
                self.event(EventKind::Presence(actor));
            }
            Command::Selection { selection } => {
                if selection.is_some_and(|s| !valid_selection(s)) {
                    return Err(invalid_coordinates());
                }
                if participant.selection == *selection {
                    return Ok(());
                }
                participant.selection = *selection;
                self.event(EventKind::Presence(actor));
            }
            Command::RequestControl => {
                if !participant.can_control {
                    return Err(Error::Denied);
                }
                if self.writer == Some(actor)
                    || self.requests.values().any(|r| r.participant == actor)
                {
                    return Ok(());
                }
                let request = ControlRequest {
                    id: Uuid::new_v4(),
                    participant: actor,
                };
                self.requests.insert(request.id, request.clone());
                self.event(EventKind::ControlRequested(request));
            }
            Command::CancelControl => {
                if let Some(id) = self
                    .requests
                    .values()
                    .find(|r| r.participant == actor)
                    .map(|r| r.id)
                {
                    self.decided(id, false);
                }
            }
            Command::Annotate {
                id,
                selection,
                text: body,
            } => {
                text(body, MAX_TEXT)?;
                if !valid_selection(*selection) {
                    return Err(invalid_coordinates());
                }
                if let Some(previous) = self.annotations.get(id) {
                    if previous.participant != actor {
                        return Err(Error::Denied);
                    }
                } else if self.annotations.len() >= MAX_ANNOTATIONS
                    || self
                        .annotations
                        .values()
                        .filter(|a| a.participant == actor)
                        .count()
                        >= 8
                {
                    return Err(Error::Busy);
                }
                self.annotations.insert(
                    *id,
                    Annotation {
                        id: *id,
                        participant: actor,
                        selection: *selection,
                        text: body.clone(),
                    },
                );
                self.event(EventKind::AnnotationChanged(*id));
            }
            Command::RemoveAnnotation { id } => {
                if self
                    .annotations
                    .get(id)
                    .is_some_and(|a| a.participant != actor)
                {
                    return Err(Error::Denied);
                }
                if self.annotations.remove(id).is_some() {
                    self.event(EventKind::AnnotationRemoved(*id));
                }
            }
            Command::Notify {
                participant: target,
                text: body,
            } => {
                text(body, MAX_TEXT)?;
                if target.is_some_and(|id| !self.participants.contains_key(&id)) {
                    return Err(Error::Denied);
                }
                self.event(EventKind::Notification {
                    from: actor,
                    to: *target,
                    text: body.clone(),
                });
            }
            Command::DecideControl { .. } | Command::Handoff { .. } => {
                unreachable!("host owns writer leases")
            }
        }
        Ok(())
    }
}
fn text(value: &str, maximum: usize) -> Result<()> {
    if value.len() > maximum || value.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "collaboration text exceeds its bound or contains control characters".into(),
        ));
    }
    Ok(())
}
fn invalid_coordinates() -> Error {
    Error::Invalid("collaboration coordinates must be inside the visible grid".into())
}

impl Client {
    pub async fn collaboration(&self) -> Result<Snapshot> {
        snapshot_response(self.call(Request::Collaboration).await?)
    }
    pub async fn collaborate(&self, command: Command) -> Result<Snapshot> {
        snapshot_response(self.call(Request::Collaborate(command)).await?)
    }
    /// Long-poll on an independent stream. Cancelling it does not release control.
    pub async fn watch_collaboration(&self, since: Option<Cursor>) -> Result<Snapshot> {
        snapshot_response(self.call(Request::CollaborationWatch { since }).await?)
    }
}
fn snapshot_response(response: Response) -> Result<Snapshot> {
    match response {
        Response::Collaboration(snapshot) => Ok(snapshot),
        _ => Err(crate::validation::unexpected()),
    }
}
#[cfg(feature = "device")]
impl crate::device::DeviceClient {
    pub async fn collaboration(&self, host: EndpointId, session: SessionId) -> Result<Snapshot> {
        snapshot_response(
            self.remote(host, Some(session), Request::Collaboration)
                .await?,
        )
    }
    pub async fn collaborate(
        &self,
        host: EndpointId,
        session: SessionId,
        command: Command,
    ) -> Result<Snapshot> {
        snapshot_response(
            self.remote(host, Some(session), Request::Collaborate(command))
                .await?,
        )
    }
    pub async fn watch_collaboration(
        &self,
        host: EndpointId,
        session: SessionId,
        since: Option<Cursor>,
    ) -> Result<Snapshot> {
        snapshot_response(
            self.remote(host, Some(session), Request::CollaborationWatch { since })
                .await?,
        )
    }
}

#[cfg(test)]
mod tests;
