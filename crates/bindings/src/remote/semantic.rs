//! Bounded host semantic pages; subscriptions own cursors, not background tasks.
use super::*;
use crate::{SemanticCommand, SemanticTimelineBatch, TerminalIntelligence};
use std::sync::Mutex;
use terminal_engine_remote::{SemanticCursor, SemanticUpdate};

#[derive(Clone, uniffi::Record)]
pub struct RemoteSemanticCursor {
    pub session_id: String,
    pub revision: u64,
    pub enabled: bool,
}
impl RemoteSemanticCursor {
    pub(crate) fn native(self) -> Result<SemanticCursor> {
        Ok(SemanticCursor {
            session: serde_json::from_value(serde_json::Value::String(self.session_id))
                .map_err(invalid)?,
            revision: self.revision,
            enabled: self.enabled,
        })
    }
}
impl From<SemanticCursor> for RemoteSemanticCursor {
    fn from(value: SemanticCursor) -> Self {
        Self {
            session_id: value.session.to_string(),
            revision: value.revision,
            enabled: value.enabled,
        }
    }
}

#[derive(uniffi::Record)]
pub struct RemoteSemanticSnapshot {
    pub intelligence: TerminalIntelligence,
    pub active_command_id: Option<u64>,
    pub commands: Vec<SemanticCommand>,
}

#[derive(uniffi::Record)]
pub struct RemoteSemanticUpdate {
    pub cursor: RemoteSemanticCursor,
    pub timeline: SemanticTimelineBatch,
    pub snapshot: Option<RemoteSemanticSnapshot>,
}
impl From<SemanticUpdate> for RemoteSemanticUpdate {
    fn from(value: SemanticUpdate) -> Self {
        Self {
            cursor: value.cursor.into(),
            timeline: value.timeline,
            snapshot: value.snapshot.map(|snapshot| RemoteSemanticSnapshot {
                intelligence: snapshot.intelligence,
                active_command_id: snapshot.active_command_id,
                commands: snapshot.commands,
            }),
        }
    }
}

#[derive(uniffi::Object)]
pub struct RemoteSemanticSubscription {
    client: Arc<RemoteClient>,
    cursor: Arc<Mutex<Option<SemanticCursor>>>,
    reading: Arc<AsyncMutex<()>>,
    closed: tokio::sync::watch::Sender<bool>,
}

#[uniffi::export]
impl RemoteClient {
    /// Read current host evidence, including a snapshot, without changing a subscription cursor.
    /// Requires negotiated semantic support and remote history access.
    pub fn semantic_snapshot(&self) -> Result<RemoteSemanticUpdate> {
        self.run(|client, _| async move {
            match client
                .call(Request::SemanticWatch { since: None })
                .await
                .map_err(remote)?
            {
                Response::SemanticUpdate(update) => Ok(update.into()),
                response => Err(unexpected(response)),
            }
        })
    }

    /// None starts with current evidence; a persisted cursor resumes retained observations.
    /// No background reader runs. Each next call retrieves at most one native page.
    pub fn subscribe_semantic(
        self: Arc<Self>,
        since: Option<RemoteSemanticCursor>,
    ) -> Result<Arc<RemoteSemanticSubscription>> {
        let cursor = since.map(RemoteSemanticCursor::native).transpose()?;
        self.run(move |client, _| async move {
            client.subscribe_semantic(cursor).await.map_err(remote)?;
            Ok(())
        })?;
        let (closed, _) = tokio::sync::watch::channel(false);
        Ok(Arc::new(RemoteSemanticSubscription {
            client: self,
            cursor: Arc::new(Mutex::new(cursor)),
            reading: Arc::new(AsyncMutex::new(())),
            closed,
        }))
    }
}

#[uniffi::export]
impl RemoteSemanticSubscription {
    /// Last successfully returned cursor. Timeout, cancellation and failures do not advance it.
    pub fn cursor(&self) -> Result<Option<RemoteSemanticCursor>> {
        Ok(self
            .cursor
            .lock()
            .map_err(|_| failed("semantic cursor lock poisoned"))?
            .map(Into::into))
    }

    /// Wait event-first under one deadline. Handle timeline.gap before using transitions.
    /// Concurrent reads serialize within the same deadline; other client calls remain available.
    pub fn next(&self, timeout_ms: u32) -> Result<RemoteSemanticUpdate> {
        if timeout_ms == 0 {
            return Err(invalid("semantic watch timeout must be greater than zero"));
        }
        let cursor = self.cursor.clone();
        let reading = self.reading.clone();
        let mut closed = self.closed.subscribe();
        self.client.run(move |client, _| async move {
            if *closed.borrow() { return Err(RemoteError::Closed); }
            tokio::select! {
                biased;
                _ = closed.changed() => Err(RemoteError::Closed),
                result = tokio::time::timeout(Duration::from_millis(u64::from(timeout_ms)), async move {
                    let _reading = reading.lock().await;
                    let since = *cursor.lock().map_err(|_| failed("semantic cursor lock poisoned"))?;
                    match client.call(Request::SemanticWatch { since }).await.map_err(remote)? {
                        Response::SemanticUpdate(update) => {
                            *cursor.lock().map_err(|_| failed("semantic cursor lock poisoned"))? = Some(update.cursor);
                            Ok(update.into())
                        }
                        response => Err(unexpected(response)),
                    }
                }) => result.map_err(|_| RemoteError::TimedOut)?,
            }
        })
    }

    /// Cancel this subscription and pending reads, without closing the client or session.
    pub fn cancel(&self) {
        self.closed.send_replace(true);
    }
}
