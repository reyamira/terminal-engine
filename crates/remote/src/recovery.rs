//! Bounded recovery for one native connection and its input receipts.
//!
//! Unlike [`crate::mobility::Synchronizer`], this controller does not maintain a
//! terminal replica. It follows native connection loss, reconciles input UUIDs,
//! and resumes immutable artifact downloads. Both use the same platform events.
//! Use one owner for recovery of a connection; do not run both recovery loops on
//! the same client. Do not change the attachment through retained `Client` clones.
//! Recovery never repeats a mutation or claims writer authority.

mod inputs;

use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{
    Client, Error, Lifecycle, Request, Response, Result, SessionId, artifact::Manifest,
    mobility::RecoveryEvent,
};
pub use inputs::InputEvidence;
use inputs::Inputs;

/// Retry decisions depend on typed errors, never on diagnostic text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailureClass {
    Transport,
    Uncertain,
    Authorization,
    Contention,
    Protocol,
    Application,
}

pub fn classify_failure(error: &Error) -> FailureClass {
    match error {
        Error::Disconnected(_) | Error::Io(_) => FailureClass::Transport,
        Error::Uncertain(_) => FailureClass::Uncertain,
        Error::Denied => FailureClass::Authorization,
        Error::Busy | Error::WriterOwned => FailureClass::Contention,
        Error::Invalid(_) => FailureClass::Protocol,
        Error::Remote(_) | Error::Engine(_) | Error::Persistence(_) => FailureClass::Application,
    }
}

/// Limits apply in addition to the native client's own bounded dial attempts.
#[derive(Clone, Debug)]
pub struct Config {
    pub attempts: usize,
    pub backoff: Duration,
    /// Total deadline, including recovery admission, attachment and receipts.
    pub timeout: Duration,
    /// Includes acknowledged records until explicitly forgotten. No silent eviction.
    pub max_inputs: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            attempts: 2,
            backoff: Duration::from_millis(200),
            timeout: Duration::from_secs(30),
            max_inputs: 256,
        }
    }
}

impl Config {
    fn validate(&self) -> Result<()> {
        if !(1..=8).contains(&self.attempts)
            || self.backoff > Duration::from_secs(30)
            || self.timeout.is_zero()
            || self.timeout > Duration::from_secs(300)
            || !(1..=4096).contains(&self.max_inputs)
        {
            return Err(Error::Invalid("invalid recovery limits".into()));
        }
        Ok(())
    }
}

/// Clones share bounded evidence and serialize recovery, not ordinary calls.
#[derive(Clone)]
pub struct Controller {
    inner: Arc<Inner>,
}

struct Inner {
    client: Client,
    session: SessionId,
    config: Config,
    recovery: Mutex<()>,
    inputs: Arc<Inputs>,
}

impl Controller {
    /// Select an existing session. This does not claim or release a writer lease.
    pub async fn attach(client: Client, session: SessionId, config: Config) -> Result<Self> {
        config.validate()?;
        client.call(Request::Attach { session }).await?;
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                session,
                inputs: Arc::new(Inputs::new(config.max_inputs)),
                config,
                recovery: Mutex::new(()),
            }),
        })
    }

    pub fn session(&self) -> SessionId {
        self.inner.session
    }

    /// Snapshot all tracked UUIDs without storing input text or key events.
    pub fn inputs(&self) -> Vec<InputEvidence> {
        self.inner.inputs.snapshot()
    }

    /// Explicitly discard evidence. An in-flight input cannot be forgotten.
    pub fn forget_input(&self, id: crate::Uuid) -> Result<bool> {
        self.inner.inputs.forget(id)
    }

    /// The only controller operation that requests writer authority.
    /// Recovery of a failed claim never retries the claim itself.
    pub async fn claim_writer(&self) -> Result<()> {
        let result = self.inner.client.call(Request::Claim).await;
        if result.as_ref().is_err_and(recoverable) {
            let _ = self.recover(RecoveryEvent::Wake).await;
        }
        result.map(|_| ())
    }

    /// Read-only requests may retry. Every mutation is submitted at most once.
    /// An uncertain input remains uncertain even if its receipt is unavailable.
    /// Attachment changes and writer claims require their explicit owner APIs.
    pub async fn call(&self, request: Request) -> Result<Response> {
        if matches!(
            request,
            Request::Attach { .. }
                | Request::AttachControlled { .. }
                | Request::DetachIdle
                | Request::Claim
        ) {
            return Err(Error::Invalid(
                "recovery owns the attachment; use claim_writer for writer authority".into(),
            ));
        }
        let guard = request
            .input_id()
            .map(|id| self.inner.inputs.begin(id))
            .transpose()?;
        if !request.is_safe_read() {
            let result = self.inner.client.call(request).await;
            if let Some(guard) = guard {
                guard.finish(&result);
            }
            if result.as_ref().is_err_and(recoverable) {
                // Receipt recovery must not turn a failed mutation into a replay,
                // or replace its original failure with a recovery failure.
                let _ = self.recover(RecoveryEvent::Wake).await;
            }
            return result;
        }
        for attempt in 0..=self.inner.config.attempts {
            let result = self.inner.client.call(request.clone()).await;
            if attempt == self.inner.config.attempts || !result.as_ref().is_err_and(recoverable) {
                if let (Request::Receipt { id }, Ok(Response::Input(status))) = (&request, &result)
                {
                    self.inner.inputs.reconcile(*id, status.clone());
                }
                return result;
            }
            self.recover(RecoveryEvent::Wake).await?;
        }
        unreachable!("bounded final attempt returns")
    }

    /// Reconnect and reconcile uncertain and undelivered inputs under one deadline.
    /// Retry forces replacement; wake/network events preserve a healthy writer.
    pub async fn recover(&self, event: RecoveryEvent) -> Result<()> {
        let generation = self.inner.client.generation();
        tokio::time::timeout(self.inner.config.timeout, async {
            let _guard = self.inner.recovery.lock().await;
            if self.inner.client.lifecycle() == Lifecycle::Closed {
                return Err(Error::Disconnected("client is closed".into()));
            }
            // A concurrent recovery already restored the connection.
            if self.inner.client.generation() != generation
                && self.inner.client.lifecycle() == Lifecycle::Connected
            {
                return self.reconcile_inputs().await;
            }
            for attempt in 0..self.inner.config.attempts {
                if attempt > 0 {
                    tokio::time::sleep(self.inner.config.backoff).await;
                }
                let result = match event {
                    RecoveryEvent::Retry => self.inner.client.reconnect().await,
                    RecoveryEvent::Wake | RecoveryEvent::NetworkChanged => {
                        self.inner.client.resume().await
                    }
                };
                let result = match result {
                    Ok(()) => self.reconcile_inputs().await,
                    Err(error) => Err(error),
                };
                match result {
                    Err(error)
                        if classify_failure(&error) == FailureClass::Transport
                            && attempt + 1 < self.inner.config.attempts => {}
                    other => return other,
                }
            }
            unreachable!("validated positive attempt count")
        })
        .await
        .map_err(|_| Error::Disconnected("recovery deadline exceeded".into()))?
    }

    /// Query each unresolved UUID once. Unknown evidence never permits a resend.
    /// This method uses native read-only retries; it never calls `recover` recursively.
    pub async fn reconcile_inputs(&self) -> Result<()> {
        tokio::time::timeout(self.inner.config.timeout, async {
            for id in self.inner.inputs.unresolved() {
                let response = self.inner.client.call(Request::Receipt { id }).await?;
                let Response::Input(status) = response else {
                    return Err(Error::Invalid("unexpected input receipt response".into()));
                };
                self.inner.inputs.reconcile(id, status);
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::Disconnected("receipt reconciliation deadline exceeded".into()))?
    }

    /// Resume the same immutable manifest and partial file after interruption.
    /// Local file errors stop immediately; only disconnected downloads restart.
    pub async fn download_artifact(
        &self,
        manifest: &Manifest,
        file: &mut std::fs::File,
    ) -> Result<()> {
        if manifest.session != self.inner.session {
            return Err(Error::Invalid("artifact belongs to another session".into()));
        }
        for attempt in 0..=self.inner.config.attempts {
            match self.inner.client.download_artifact(manifest, file).await {
                Err(Error::Disconnected(_)) if attempt < self.inner.config.attempts => {
                    self.recover(RecoveryEvent::Wake).await?;
                }
                other => return other,
            }
        }
        unreachable!("bounded final attempt returns")
    }

    /// Follow native loss events without polling or a hidden background task.
    /// Exhausted recovery returns to the owner, which can wait for a platform event.
    /// Use `recover` for platform wake, network-change, or explicit retry events.
    pub async fn run(&self, cancel: &CancellationToken) -> Result<()> {
        let mut lifecycle = self.inner.client.subscribe_lifecycle();
        loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let state = *lifecycle.borrow_and_update();
            match state {
                Lifecycle::Closed => return Ok(()),
                Lifecycle::Disconnected => {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Ok(()),
                        result = self.recover(RecoveryEvent::Wake) => result?,
                    }
                    continue;
                }
                Lifecycle::Connected | Lifecycle::Reconnecting => {}
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(()),
                result = lifecycle.changed() => {
                    if result.is_err() { return Ok(()); }
                }
            }
        }
    }
}

fn recoverable(error: &Error) -> bool {
    matches!(
        classify_failure(error),
        FailureClass::Transport | FailureClass::Uncertain
    )
}

#[cfg(test)]
mod tests;
