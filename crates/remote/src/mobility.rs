//! Persistent references, offline inspection, and event-driven replica recovery.
//! References identify sessions; they never contain credentials or writer authority.

mod storage;
pub use storage::MAX_RECORD_BYTES;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::{
    Cursor, EndpointId, Error, Result, SessionId, SyncOutcome,
    target::{Target, TargetClient},
};

/// Stable identity across client restarts and changes to network routes.
/// The owner key must come from an authenticated pairing, not terminal output.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRef {
    pub owner: EndpointId,
    pub session: SessionId,
}

impl SessionRef {
    fn validate_target(self, target: &Target) -> Result<()> {
        if target.host().is_some_and(|owner| owner != self.owner) {
            return Err(Error::Invalid(
                "session reference belongs to another host".into(),
            ));
        }
        Ok(())
    }

    /// Check current, authorized membership without creating or claiming a session.
    /// Local targets rely on the caller's trusted mapping from owner key to Host.
    pub async fn rediscover(self, target: &Target) -> Result<bool> {
        self.validate_target(target)?;
        Ok(target.sessions().await?.contains(&self.session))
    }

    /// Attach to exactly this session, read-only, without fallback or recreation.
    /// The caller supplies current routing and credentials separately.
    pub async fn attach(self, target: Target) -> Result<TargetClient> {
        self.validate_target(&target)?;
        target.attach(self.session).await
    }
}

/// A bounded inspection copy, not a native snapshot or proof of current state.
/// Text and intelligence remain untrusted child output. No writes can be replayed.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfflineView {
    pub cursor: Cursor,
    pub columns: u32,
    pub rows: u32,
    pub visible_text: String,
    pub intelligence: terminal_engine::TerminalIntelligence,
    pub exited: bool,
    pub output_drained: bool,
    pub exit_code: Option<i32>,
}

/// One persisted session selection, optionally with authorized offline content.
/// Save only in application-controlled storage. Saving does not retain a grant.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRecord {
    pub reference: SessionRef,
    pub offline: Option<OfflineView>,
}

impl SessionRecord {
    pub fn new(reference: SessionRef) -> Self {
        Self {
            reference,
            offline: None,
        }
    }

    /// Capture only the currently authorized replica, without another host request.
    pub fn capture(reference: SessionRef, target: &TargetClient) -> Result<Self> {
        if target.session_id() != reference.session
            || target.host().is_some_and(|owner| owner != reference.owner)
        {
            return Err(Error::Invalid(
                "offline view belongs to another session".into(),
            ));
        }
        let observation = target.observation()?;
        let replica = target.replica();
        let offline = OfflineView {
            cursor: replica
                .cursor()
                .ok_or_else(|| Error::Invalid("full sync required".into()))?,
            columns: observation.session.columns,
            rows: observation.session.rows,
            visible_text: observation.visible_text,
            intelligence: observation.intelligence,
            exited: replica.is_exited(),
            output_drained: replica.output_drained(),
            exit_code: replica.exit_code(),
        };
        Ok(Self {
            reference,
            offline: Some(offline),
        })
    }

    fn validate(&self) -> Result<()> {
        if self
            .offline
            .as_ref()
            .is_some_and(|view| view.cursor.session != self.reference.session)
        {
            return Err(Error::Invalid(
                "offline cursor belongs to another session".into(),
            ));
        }
        Ok(())
    }
}

/// Platform notifications. They trigger one bounded recovery attempt, not polling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RecoveryEvent {
    NetworkChanged,
    Wake,
    Retry,
}

/// Coalescing recovery notifications, with constant memory while disconnected.
#[derive(Clone)]
pub struct RecoverySignal(watch::Sender<RecoveryEvent>);

impl RecoverySignal {
    pub fn notify(&self, event: RecoveryEvent) {
        self.0.send_replace(event);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SynchronizationState {
    /// A refresh completed. `Full` requires rebinding session-derived handles.
    Synchronized(SyncOutcome),
    /// Bounded transport recovery failed. Wait for a platform event or explicit retry.
    Offline(String),
    Complete,
    Cancelled,
}

/// Owns one fixed target and automatically follows retained updates.
/// No background tasks, unbounded queues, input replay, or writer reclaim.
/// The owner decides when to spawn `run`, retain offline content, and stop it.
pub struct Synchronizer {
    target: TargetClient,
    recovery: watch::Receiver<RecoveryEvent>,
}

impl Synchronizer {
    pub fn new(target: TargetClient) -> (Self, RecoverySignal) {
        let (sender, recovery) = watch::channel(RecoveryEvent::Retry);
        (Self { target, recovery }, RecoverySignal(sender))
    }

    pub fn target(&self) -> &TargetClient {
        &self.target
    }

    /// Access between runs for explicit input, writer claim, handoff, or release.
    pub fn target_mut(&mut self) -> &mut TargetClient {
        &mut self.target
    }

    pub fn into_target(self) -> TargetClient {
        self.target
    }

    /// Report each applied update. After exhausted transport recovery, sleep until
    /// a recovery notification. Authorization and protocol errors stop immediately.
    /// Cancellation keeps the cached replica and never releases or claims a writer.
    pub async fn run(
        &mut self,
        cancel: &CancellationToken,
        mut changed: impl FnMut(&TargetClient, SynchronizationState),
    ) -> Result<()> {
        let mut offline = false;
        let mut needs_sync = true;
        loop {
            if cancel.is_cancelled() {
                changed(&self.target, SynchronizationState::Cancelled);
                return Ok(());
            }
            if !offline && !needs_sync && self.target.replica().is_complete() {
                changed(&self.target, SynchronizationState::Complete);
                return Ok(());
            }
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    changed(&self.target, SynchronizationState::Cancelled);
                    return Ok(());
                }
                event = self.recovery.changed() => {
                    if event.is_err() {
                        // A closed signal cannot produce future recovery events.
                        return Err(Error::Disconnected("recovery signal closed".into()));
                    }
                    let event = *self.recovery.borrow_and_update();
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            changed(&self.target, SynchronizationState::Cancelled);
                            return Ok(());
                        }
                        result = async {
                            match event {
                                RecoveryEvent::Retry => self.target.reconnect().await,
                                RecoveryEvent::Wake | RecoveryEvent::NetworkChanged => self.target.resume().await,
                            }
                        } => result,
                    }
                }
                result = async {
                    if needs_sync { self.target.sync().await } else { self.target.watch().await }
                }, if !offline => result,
            };
            match result {
                Ok(outcome) => {
                    offline = false;
                    needs_sync = false;
                    changed(&self.target, SynchronizationState::Synchronized(outcome));
                }
                Err(error @ (Error::Disconnected(_) | Error::Io(_))) => {
                    offline = true;
                    changed(
                        &self.target,
                        SynchronizationState::Offline(error.to_string()),
                    );
                }
                Err(error) => return Err(error),
            }
        }
    }
}
