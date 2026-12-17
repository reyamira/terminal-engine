//! Client-side coordination of explicit, independently attached rooms.

use super::{Command, Cursor, Snapshot};
use crate::{Error, Result, mobility::SessionRef, target::TargetClient};
use futures_util::{StreamExt, stream};
use tokio_util::sync::CancellationToken;

/// Hard ceiling on simultaneous room subscriptions in one coordinator.
pub const MAX_ROOMS: usize = 32;

/// A rejected insertion retains its client, including any writer lease evidence.
pub struct InsertError {
    pub error: Error,
    pub client: TargetClient,
}

impl std::fmt::Debug for InsertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InsertError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// One authenticated room. Cached presence is not proof of a live writer lease.
pub struct Presence {
    reference: SessionRef,
    client: TargetClient,
    snapshot: Option<Snapshot>,
    delivered: Option<Cursor>,
    identity: Option<crate::Uuid>,
}

impl Presence {
    // A caller can replace the entire target through client_mut. Recheck the
    // binding before dispatch, not only when validating the response.
    fn validate_target(reference: SessionRef, client: &TargetClient) -> Result<()> {
        if client.session_id() != reference.session
            || client.host().is_some_and(|owner| owner != reference.owner)
        {
            return Err(Error::Invalid(
                "collaboration target does not match room".into(),
            ));
        }
        Ok(())
    }

    pub fn reference(&self) -> SessionRef {
        self.reference
    }

    /// None until an initial watch/refresh succeeds, or after a failed operation.
    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    fn accept(&mut self, mut snapshot: Snapshot, delivered: bool) -> Result<()> {
        if snapshot.cursor.session != self.reference.session {
            return Err(crate::validation::unexpected());
        }
        let reset = self.identity.is_some_and(|id| id != snapshot.you)
            || self
                .delivered
                .is_some_and(|cursor| cursor.incarnation != snapshot.cursor.incarnation);
        // A replaced attachment has no continuity of notifications or authority.
        if reset {
            snapshot.events.clear();
            snapshot.gap = true;
        }
        if !reset
            && self.snapshot.as_ref().is_some_and(|current| {
                current.cursor.incarnation == snapshot.cursor.incarnation
                    && current.cursor.revision > snapshot.cursor.revision
            })
        {
            return Ok(());
        }
        self.identity = Some(snapshot.you);
        if delivered || reset || self.delivered.is_none() {
            self.delivered = Some(snapshot.cursor);
        }
        self.snapshot = Some(snapshot);
        Ok(())
    }
}

/// Multiplexes bounded room watches without a background task or polling timer.
/// Each room owns a fixed-session target; identities and cursors never cross rooms.
/// Drop does not perform network work. Explicitly close or remove owned clients.
pub struct Coordinator {
    rooms: Vec<Presence>,
    next_room: usize,
    capacity: usize,
}

impl Coordinator {
    /// Every selected room can watch concurrently, so an idle room cannot block another.
    pub fn new(capacity: usize) -> Result<Self> {
        if capacity == 0 || capacity > MAX_ROOMS {
            return Err(Error::Invalid(format!(
                "collaboration room capacity must be between 1 and {MAX_ROOMS}"
            )));
        }
        Ok(Self {
            rooms: Vec::new(),
            next_room: 0,
            capacity,
        })
    }

    /// Insert an already attached target without claiming control or changing presence.
    /// For local targets, the application supplies the trusted owner-key mapping.
    pub fn insert(
        &mut self,
        reference: SessionRef,
        client: TargetClient,
    ) -> std::result::Result<(), InsertError> {
        let error = if let Err(error) = Presence::validate_target(reference, &client) {
            Some(error)
        } else if self.rooms.iter().any(|room| room.reference == reference) {
            Some(Error::Invalid("collaboration room already selected".into()))
        } else if self.rooms.len() == self.capacity {
            Some(Error::Busy)
        } else if client.is_closed() {
            Some(Error::Disconnected("collaboration target is closed".into()))
        } else {
            None
        };
        if let Some(error) = error {
            return Err(InsertError { error, client });
        }
        self.rooms.push(Presence {
            reference,
            client,
            snapshot: None,
            delivered: None,
            identity: None,
        });
        Ok(())
    }

    pub fn rooms(&self) -> &[Presence] {
        &self.rooms
    }

    pub fn get(&self, reference: SessionRef) -> Option<&Presence> {
        self.rooms.iter().find(|room| room.reference == reference)
    }

    /// Return ownership without releasing the host lease. Close the returned target explicitly.
    pub fn remove(&mut self, reference: SessionRef) -> Option<TargetClient> {
        let index = self
            .rooms
            .iter()
            .position(|room| room.reference == reference)?;
        Some(self.rooms.remove(index).client)
    }

    /// Invalidate cached presence before exposing terminal or recovery operations.
    /// Cached presence stays unavailable until a room update or refresh succeeds.
    /// No old command is replayed.
    pub fn client_mut(&mut self, reference: SessionRef) -> Option<&mut TargetClient> {
        let room = self
            .rooms
            .iter_mut()
            .find(|room| room.reference == reference)?;
        room.snapshot = None;
        Some(&mut room.client)
    }

    /// Read current state without consuming undelivered events in the next watch.
    /// A failed refresh hides stale presence but retains the client for explicit recovery.
    pub async fn refresh(&mut self, reference: SessionRef) -> Result<&Snapshot> {
        let room = self.room_mut(reference)?;
        room.snapshot = None;
        let snapshot = room.client.collaboration().await?;
        room.accept(snapshot, false)?;
        Ok(room.snapshot.as_ref().unwrap())
    }

    /// Send exactly one explicit command through the existing host grant/lease checks.
    /// Handoff uses TargetClient's writer evidence; this never claims control implicitly.
    /// Failure or cancellation hides stale presence and never retries a mutation.
    pub async fn command(&mut self, reference: SessionRef, command: Command) -> Result<&Snapshot> {
        let room = self.room_mut(reference)?;
        room.snapshot = None;
        let snapshot = match command {
            Command::Handoff { participant } => room.client.handoff(participant).await?,
            other => room.client.collaborate(other).await?,
        };
        // Command responses carry current state, not events since our last delivery.
        room.accept(snapshot, false)?;
        Ok(room.snapshot.as_ref().unwrap())
    }

    /// Wait for one room change. Other pending watches are dropped before returning.
    /// None means cancellation (or no selected rooms). Cancellation does not release leases.
    /// On room failure, only that room loses cached presence. Call again to explicitly retry.
    /// There is no idle deadline, automatic write retry, or background reconnect loop.
    pub async fn watch(
        &mut self,
        cancel: &CancellationToken,
    ) -> Option<(SessionRef, Result<&Snapshot>)> {
        let outcome = {
            let count = self.rooms.len();
            let start = self.next_room.min(count.saturating_sub(1));
            let (head, tail) = self.rooms.split_at_mut(start);
            let watches = stream::iter(tail.iter_mut().chain(head.iter_mut()).enumerate())
                .map(|(offset, room)| async move {
                    let index = (start + offset) % count;
                    if let Err(error) = Presence::validate_target(room.reference, &room.client) {
                        return (index, Err(error));
                    }
                    let since = room.delivered;
                    let result = match room.client.watch_collaboration(since).await {
                        // Unshare/re-share invalidates the old room incarnation. Read
                        // current authorized state once; never replay a command.
                        Err(error) if since.is_some() && cursor_mismatch(&error) => {
                            room.client.collaboration().await
                        }
                        result => result,
                    };
                    (index, result)
                })
                .buffer_unordered(self.capacity);
            tokio::pin!(watches);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                outcome = watches.next() => outcome,
            }
        };
        let (index, result) = outcome?;
        self.next_room = (index + 1) % self.rooms.len();
        let room = &mut self.rooms[index];
        let result = match result {
            Ok(snapshot) => room.accept(snapshot, true),
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => Some((room.reference, Ok(room.snapshot.as_ref().unwrap()))),
            Err(error) => {
                room.snapshot = None;
                Some((room.reference, Err(error)))
            }
        }
    }

    /// Try every close. Failed targets remain owned for an explicit later close.
    pub async fn close(&mut self) -> Vec<(SessionRef, Result<()>)> {
        stream::iter(self.rooms.iter_mut())
            .map(|room| async move {
                room.snapshot = None;
                (room.reference, room.client.close().await)
            })
            .buffer_unordered(self.capacity)
            .collect()
            .await
    }

    fn room_mut(&mut self, reference: SessionRef) -> Result<&mut Presence> {
        let room = self
            .rooms
            .iter_mut()
            .find(|room| room.reference == reference)
            .ok_or_else(|| Error::Invalid("collaboration room is not selected".into()))?;
        Presence::validate_target(reference, &room.client)?;
        Ok(room)
    }
}

// The existing wire reports host errors as text, while local targets retain
// their variant. Recover only this cursor failure, not denial or transport loss.
fn cursor_mismatch(error: &Error) -> bool {
    match error {
        Error::Invalid(message) => message == super::CURSOR_MISMATCH,
        Error::Remote(message) => {
            message.strip_prefix("invalid remote request: ") == Some(super::CURSOR_MISMATCH)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
