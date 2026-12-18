//! Host-owned live attachments, writer leases, and bounded state synchronization.
//!
//! Keep this registry beside the host's [`crate::Scheduler`]. Disconnecting an
//! attachment never removes a session or stops its process. Handles identify
//! connections, not users: the host must authorize every operation separately.
//!
//! ```
//! use std::num::NonZeroUsize;
//! use terminal_engine::{Scheduler, Session, SessionOptions, attachment::{AttachmentRegistry, StateSync}};
//!
//! let mut scheduler = Scheduler::default();
//! let id = scheduler.insert(Session::replay(SessionOptions::default())?)?;
//! let mut attachments = AttachmentRegistry::new(NonZeroUsize::new(8).unwrap());
//! attachments.insert(id, String::new());
//! let reader = attachments.attach(id)?;
//! let writer = attachments.claim_writer(&reader)?; // Host authorization comes first.
//! assert_eq!(attachments.validate_writer(&writer)?, id);
//! let cursor = attachments.cursor(&reader)?;
//! attachments.publish(id, "ready".to_owned(), "ready".to_owned())?;
//! match attachments.sync(&reader, Some(cursor))? {
//!     StateSync::Updates { updates, .. } => assert_eq!(updates[0].delta, "ready"),
//!     StateSync::Full { .. } => panic!("retained cursor must be incremental"),
//! }
//! attachments.disconnect(&reader)?;
//! assert!(attachments.validate_writer(&writer).is_err());
//! assert!(scheduler.session(id).is_some()); // The host still owns the session.
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use crate::SessionId;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    num::NonZeroUsize,
};
use uuid::Uuid;

/// An opaque read-only attachment. Copying it does not acquire input authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    host: Uuid,
    session: SessionId,
    id: Uuid,
}

impl Attachment {
    pub fn session_id(&self) -> SessionId {
        self.session
    }
}

/// A revocable, exclusive writer capability issued to one attachment.
/// Hosts must still apply their own authorization policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriterLease {
    attachment: Attachment,
    generation: Uuid,
}

/// A position in one session incarnation's state journal, not an input capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SyncCursor {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    host: Uuid,
    session: SessionId,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    incarnation: Uuid,
    sequence: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AttachmentError {
    MissingSession,
    StaleAttachment,
    WriterOwned,
    StaleWriter,
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingSession => "The session is not registered.",
            Self::StaleAttachment => "The attachment is disconnected or belongs to another host.",
            Self::WriterOwned => "Another attachment owns input.",
            Self::StaleWriter => "The writer lease is released, revoked, or disconnected.",
        })
    }
}
impl std::error::Error for AttachmentError {}

/// One host-published delta. Apply deltas in sequence order.
#[derive(Debug, Serialize)]
pub struct StateUpdate<D> {
    pub sequence: u64,
    pub delta: D,
}

/// Borrowed synchronization result. A full state replaces all client state.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StateSync<'a, S, D> {
    Full {
        cursor: SyncCursor,
        state: &'a S,
    },
    Updates {
        cursor: SyncCursor,
        updates: Vec<&'a StateUpdate<D>>,
    },
}

struct Entry<S, D> {
    incarnation: Uuid,
    sequence: u64,
    state: S,
    updates: VecDeque<StateUpdate<D>>,
    attachments: BTreeSet<Uuid>,
    writer: Option<WriterLease>,
}

/// Live connection state independent of session/process ownership.
///
/// Publish only coherent snapshot/delta pairs. The host defines the delta format
/// and chooses when to publish. A bounded journal makes old cursors request full
/// state automatically. A new registry or replacement session also forces resync.
/// This type does not authenticate peers or authorize terminal operations.
pub struct AttachmentRegistry<S, D> {
    host: Uuid,
    retained_updates: NonZeroUsize,
    sessions: BTreeMap<SessionId, Entry<S, D>>,
}

impl<S, D> AttachmentRegistry<S, D> {
    pub fn new(retained_updates: NonZeroUsize) -> Self {
        Self {
            host: Uuid::new_v4(),
            retained_updates,
            sessions: BTreeMap::new(),
        }
    }

    /// Register or replace a session. Replacement invalidates all old handles.
    pub fn insert(&mut self, session: SessionId, state: S) {
        self.sessions.insert(
            session,
            Entry {
                incarnation: Uuid::new_v4(),
                sequence: 0,
                state,
                updates: VecDeque::new(),
                attachments: BTreeSet::new(),
                writer: None,
            },
        );
    }

    /// Forget attachment state; the host separately controls process removal.
    pub fn remove(&mut self, session: SessionId) -> Option<S> {
        self.sessions.remove(&session).map(|entry| entry.state)
    }

    pub fn sessions(&self) -> impl Iterator<Item = SessionId> + '_ {
        self.sessions.keys().copied()
    }

    pub fn attach(&mut self, session: SessionId) -> Result<Attachment, AttachmentError> {
        let entry = self
            .sessions
            .get_mut(&session)
            .ok_or(AttachmentError::MissingSession)?;
        let attachment = Attachment {
            host: self.host,
            session,
            id: Uuid::new_v4(),
        };
        entry.attachments.insert(attachment.id);
        Ok(attachment)
    }

    fn entry(&self, attachment: &Attachment) -> Result<&Entry<S, D>, AttachmentError> {
        let entry = self
            .sessions
            .get(&attachment.session)
            .ok_or(AttachmentError::MissingSession)?;
        if attachment.host != self.host || !entry.attachments.contains(&attachment.id) {
            return Err(AttachmentError::StaleAttachment);
        }
        Ok(entry)
    }

    pub fn validate(&self, attachment: &Attachment) -> Result<SessionId, AttachmentError> {
        self.entry(attachment).map(|_| attachment.session)
    }

    /// Release this attachment and its writer lease. Other observers stay live.
    pub fn disconnect(&mut self, attachment: &Attachment) -> Result<(), AttachmentError> {
        self.entry(attachment)?;
        let entry = self.sessions.get_mut(&attachment.session).unwrap();
        entry.attachments.remove(&attachment.id);
        if entry
            .writer
            .is_some_and(|writer| writer.attachment == *attachment)
        {
            entry.writer = None;
        }
        Ok(())
    }

    /// Idempotently claim input. This never displaces another writer.
    pub fn claim_writer(
        &mut self,
        attachment: &Attachment,
    ) -> Result<WriterLease, AttachmentError> {
        if let Some(writer) = self.entry(attachment)?.writer {
            return if writer.attachment == *attachment {
                Ok(writer)
            } else {
                Err(AttachmentError::WriterOwned)
            };
        }
        let lease = WriterLease {
            attachment: *attachment,
            generation: Uuid::new_v4(),
        };
        self.sessions.get_mut(&attachment.session).unwrap().writer = Some(lease);
        Ok(lease)
    }

    pub fn validate_writer(&self, lease: &WriterLease) -> Result<SessionId, AttachmentError> {
        if self.entry(&lease.attachment)?.writer != Some(*lease) {
            return Err(AttachmentError::StaleWriter);
        }
        Ok(lease.attachment.session)
    }

    pub fn release_writer(&mut self, lease: &WriterLease) -> Result<(), AttachmentError> {
        self.validate_writer(lease)?;
        self.sessions
            .get_mut(&lease.attachment.session)
            .unwrap()
            .writer = None;
        Ok(())
    }

    /// Host-only revocation. A reader cannot turn its handle into a writer.
    pub fn revoke_writer(
        &mut self,
        session: SessionId,
    ) -> Result<Option<WriterLease>, AttachmentError> {
        Ok(self
            .sessions
            .get_mut(&session)
            .ok_or(AttachmentError::MissingSession)?
            .writer
            .take())
    }

    pub fn writer(&self, session: SessionId) -> Option<WriterLease> {
        self.sessions.get(&session).and_then(|entry| entry.writer)
    }

    pub fn state(&self, session: SessionId) -> Option<&S> {
        self.sessions.get(&session).map(|entry| &entry.state)
    }

    pub fn publish(
        &mut self,
        session: SessionId,
        state: S,
        delta: D,
    ) -> Result<(), AttachmentError> {
        let entry = self
            .sessions
            .get_mut(&session)
            .ok_or(AttachmentError::MissingSession)?;
        if entry.sequence == u64::MAX {
            entry.incarnation = Uuid::new_v4();
            entry.sequence = 0;
            entry.updates.clear();
        }
        entry.sequence += 1;
        entry.state = state;
        if entry.updates.len() == self.retained_updates.get() {
            entry.updates.pop_front();
        }
        entry.updates.push_back(StateUpdate {
            sequence: entry.sequence,
            delta,
        });
        Ok(())
    }

    /// Drop oldest deltas until their combined host-defined weight fits the limit.
    /// This can discard an oversized newest delta; affected cursors get full state.
    pub fn limit_history(
        &mut self,
        session: SessionId,
        maximum: usize,
        weight: impl Fn(&D) -> usize,
    ) -> Result<(), AttachmentError> {
        let entry = self
            .sessions
            .get_mut(&session)
            .ok_or(AttachmentError::MissingSession)?;
        let mut retained = 0usize;
        let count = entry
            .updates
            .iter()
            .rev()
            .take_while(|update| {
                retained = retained.saturating_add(weight(&update.delta));
                retained <= maximum
            })
            .count();
        let removed = entry.updates.len() - count;
        entry.updates.drain(..removed);
        Ok(())
    }

    pub fn cursor(&self, attachment: &Attachment) -> Result<SyncCursor, AttachmentError> {
        let entry = self.entry(attachment)?;
        Ok(SyncCursor {
            host: self.host,
            session: attachment.session,
            incarnation: entry.incarnation,
            sequence: entry.sequence,
        })
    }

    pub fn sync(
        &self,
        attachment: &Attachment,
        since: Option<SyncCursor>,
    ) -> Result<StateSync<'_, S, D>, AttachmentError> {
        let entry = self.entry(attachment)?;
        let cursor = self.cursor(attachment)?;
        if let Some(since) = since
            && since.host == cursor.host
            && since.session == cursor.session
            && since.incarnation == cursor.incarnation
            && since.sequence <= cursor.sequence
            && entry
                .updates
                .front()
                .map_or(since.sequence == cursor.sequence, |first| {
                    since.sequence >= first.sequence - 1
                })
        {
            return Ok(StateSync::Updates {
                cursor,
                updates: entry
                    .updates
                    .iter()
                    .filter(|update| update.sequence > since.sequence)
                    .collect(),
            });
        }
        Ok(StateSync::Full {
            cursor,
            state: &entry.state,
        })
    }
}

#[cfg(test)]
mod tests;
