//! A reusable application connection bound to one immutable host and session.
//!
//! This wrapper never claims a writer automatically and never replays a write.
//! Use one wrapper per application/host/session: the broker's writer belongs to
//! the application identity, not to an individual wrapper. `close` releases that
//! writer without closing the shared raw `DeviceClient` endpoint.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::DeviceClient;
use crate::{
    EndpointAddr, EndpointId, Error, InputStatus, Replica, Result, SecretKey, SessionId, Uuid,
};

/// Local lease evidence, not a promise that a remote lease is still live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseState {
    /// This wrapper has not claimed, or has acknowledged a release.
    Unclaimed,
    /// The last completed writer operation acknowledged this application's lease.
    Held,
    /// A pending or failed operation could have changed the remote lease.
    /// Explicitly claim again or release; never replay uncertain input.
    Uncertain,
}

pub struct TargetClient {
    client: Arc<DeviceClient>,
    host: EndpointId,
    session: SessionId,
    replica: Replica,
    lease: LeaseState,
    closed: bool,
}

impl TargetClient {
    pub fn new(client: Arc<DeviceClient>, host: EndpointId, session: SessionId) -> Self {
        Self {
            client,
            host,
            session,
            replica: Replica::new(),
            lease: LeaseState::Unclaimed,
            closed: false,
        }
    }

    pub async fn connect(
        addr: EndpointAddr,
        key: SecretKey,
        host: EndpointId,
        session: SessionId,
    ) -> Result<Self> {
        Ok(Self::new(
            Arc::new(DeviceClient::new(addr, key).await?),
            host,
            session,
        ))
    }

    pub fn host(&self) -> EndpointId {
        self.host
    }

    pub fn session_id(&self) -> SessionId {
        self.session
    }

    pub fn replica(&self) -> &Replica {
        &self.replica
    }

    pub fn lease(&self) -> LeaseState {
        self.lease
    }

    /// Capture the current local replica without exposing mutable target identity.
    pub fn observation(&mut self) -> Result<terminal_engine::automation::Observation> {
        self.replica.observation()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub async fn sync(&mut self) -> Result<()> {
        let previous = self.begin_read()?;
        let result = self
            .client
            .sync(self.host, self.session, &mut self.replica)
            .await;
        self.finish_read(previous, result)
    }

    /// Wait for one update; an empty replica first receives a full sync.
    /// Dropping the future cancels the wait without changing the target.
    pub async fn watch(&mut self) -> Result<()> {
        let previous = self.begin_read()?;
        let result = self
            .client
            .watch(self.host, self.session, &mut self.replica)
            .await;
        self.finish_read(previous, result)
    }

    /// Return false on cancellation. The same target can wait again afterward.
    /// A cancellation already requested sends no request and preserves lease evidence.
    pub async fn sync_cancellable(&mut self, cancel: &CancellationToken) -> Result<bool> {
        self.check_open()?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(false),
            result = self.sync() => result.map(|()| true),
        }
    }

    /// Return false on cancellation, or true when a watch completes successfully.
    /// Completion includes a full initial sync or an already complete replica.
    pub async fn watch_cancellable(&mut self, cancel: &CancellationToken) -> Result<bool> {
        self.check_open()?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(false),
            result = self.watch() => result.map(|()| true),
        }
    }

    /// Explicitly acquire or reaffirm the application's writer lease.
    /// Cancellation or any error leaves uncertain evidence, never a false release.
    pub async fn claim(&mut self) -> Result<()> {
        self.check_open()?;
        self.lease = LeaseState::Uncertain;
        let result = self.client.claim(self.host, self.session).await;
        self.finish_write(result)
    }

    /// Retry release after uncertainty, including after a failed or cancelled close.
    /// A failed release never changes uncertain evidence into `Unclaimed`.
    pub async fn release(&mut self) -> Result<()> {
        if self.lease == LeaseState::Unclaimed {
            return Ok(());
        }
        self.lease = LeaseState::Uncertain;
        self.client.release(self.host, self.session).await?;
        self.lease = LeaseState::Unclaimed;
        Ok(())
    }

    /// Submit exactly once. Use a fresh ID for each intentional input.
    pub async fn input(&mut self, id: Uuid, bytes: Vec<u8>) -> Result<InputStatus> {
        self.begin_write()?;
        let result = self.client.input(self.host, self.session, id, bytes).await;
        self.finish_write(result)
    }

    /// Encode once on the live host with its current keyboard modes.
    pub async fn key(&mut self, id: Uuid, event: terminal_engine::KeyInput) -> Result<InputStatus> {
        self.begin_write()?;
        let result = self.client.key(self.host, self.session, id, event).await;
        self.finish_write(result)
    }

    pub async fn resize(&mut self, columns: u32, rows: u32) -> Result<()> {
        self.begin_write()?;
        let result = self
            .client
            .resize(self.host, self.session, columns, rows)
            .await;
        self.finish_write(result)
    }

    /// Query evidence after uncertain input. `Unknown` never permits a replay.
    pub async fn receipt(&mut self, id: Uuid) -> Result<InputStatus> {
        let previous = self.begin_read()?;
        let result = self.client.receipt(self.host, self.session, id).await;
        self.finish_read(previous, result)
    }

    /// Reject further work, then release any acknowledged or uncertain writer.
    /// This never closes the shared raw client or another target's endpoint.
    /// Call again after failure to retry release. Drop does not perform network work.
    pub async fn close(&mut self) -> Result<()> {
        self.closed = true;
        self.release().await
    }

    fn check_open(&self) -> Result<()> {
        if self.closed {
            return Err(Error::Disconnected("target client closed".into()));
        }
        Ok(())
    }

    fn begin_read(&mut self) -> Result<LeaseState> {
        self.check_open()?;
        let previous = self.lease;
        if previous == LeaseState::Held {
            // A cancelled or failed read might have reconnected the broker transport.
            self.lease = LeaseState::Uncertain;
        }
        Ok(previous)
    }

    fn finish_read<T>(&mut self, previous: LeaseState, result: Result<T>) -> Result<T> {
        if result.is_ok() {
            self.lease = previous;
        }
        result
    }

    fn begin_write(&mut self) -> Result<()> {
        self.check_open()?;
        if self.lease != LeaseState::Held {
            return Err(Error::Invalid(
                "an acknowledged writer claim is required".into(),
            ));
        }
        self.lease = LeaseState::Uncertain;
        Ok(())
    }

    fn finish_write<T>(&mut self, result: Result<T>) -> Result<T> {
        if result.is_ok() {
            self.lease = LeaseState::Held;
        }
        result
    }
}

#[cfg(test)]
mod tests;
