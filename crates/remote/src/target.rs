//! One fixed session across a local host, direct QUIC and the device broker.
//! An embedded scheduler still needs its own service and pump loop. A supervisor
//! publishes its sessions through the same device API as any other publisher.
//! Every handle starts read-only. Never replay a write after cancellation or
//! disconnection: keep its UUID and query [`TargetClient::receipt`].
//!
//! Device leases belong to an application identity. Use one handle per app and
//! session; call [`TargetClient::close`] before dropping a device target.

mod backend;
mod control;
mod reader;
pub use backend::{Target, TargetKind};
pub use control::TargetControl;
pub use reader::TargetReader;

#[cfg(feature = "device")]
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

#[cfg(feature = "device")]
use crate::device::DeviceClient;
#[cfg(feature = "device")]
use crate::{EndpointAddr, SecretKey};
use crate::{EndpointId, InputStatus, Replica, Result, SessionId, SyncOutcome, Uuid};

/// Local lease evidence, not a promise that a remote lease is still live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    /// This wrapper has not claimed, or has acknowledged a release.
    Unclaimed,
    /// The last completed writer operation acknowledged this application's lease.
    Held,
    /// A pending or failed operation could have changed the remote lease.
    /// Explicitly claim again or release; never replay uncertain input.
    Uncertain,
}

/// No addresses, host IDs, terminal contents, or input payloads.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct TargetDiagnostics {
    pub kind: TargetKind,
    pub closed: bool,
    pub lease: LeaseState,
    pub synchronized: bool,
    pub exited: bool,
    pub output_drained: bool,
    /// Last input without an acknowledgement. Not proof of non-delivery.
    pub uncertain_input: Option<Uuid>,
}

/// A fresh observation and the effect of the refresh on local views.
#[derive(Debug)]
#[non_exhaustive]
pub struct TargetObservation {
    pub outcome: SyncOutcome,
    pub observation: terminal_engine::automation::Observation,
}

/// A shared fixed-session control with a caller-thread terminal replica.
pub struct TargetClient {
    control: TargetControl,
    replica: Replica,
}

impl TargetClient {
    pub(super) fn from_control(control: TargetControl) -> Self {
        Self {
            control,
            replica: Replica::new(),
        }
    }

    /// Transfer the same attachment and its delivery evidence without retaining the replica.
    pub fn into_control(self) -> TargetControl {
        self.control
    }

    #[cfg(feature = "device")]
    pub fn new(client: Arc<DeviceClient>, host: EndpointId, session: SessionId) -> Self {
        Self::from_control(TargetControl::new(client, host, session))
    }

    #[cfg(feature = "device")]
    pub async fn connect(
        addr: EndpointAddr,
        key: SecretKey,
        host: EndpointId,
        session: SessionId,
    ) -> Result<Self> {
        Ok(Self::from_control(
            TargetControl::connect(addr, key, host, session).await?,
        ))
    }

    pub fn host(&self) -> Option<EndpointId> {
        self.control.host()
    }

    pub fn session_id(&self) -> SessionId {
        self.control.session_id()
    }

    pub fn session_ref(&self) -> Option<crate::mobility::SessionRef> {
        self.control.session_ref()
    }

    pub fn replica(&self) -> &Replica {
        &self.replica
    }

    pub fn lease(&self) -> LeaseState {
        self.control.lease()
    }

    pub fn uncertainty_id(&self) -> Option<Uuid> {
        self.control.uncertainty_id()
    }

    pub fn is_closed(&self) -> bool {
        self.control.is_closed()
    }

    pub fn diagnostics(&self) -> TargetDiagnostics {
        TargetDiagnostics {
            kind: self.control.kind(),
            closed: self.is_closed(),
            lease: self.lease(),
            synchronized: self.replica.cursor().is_some(),
            exited: self.replica.is_exited(),
            output_drained: self.replica.output_drained(),
            uncertain_input: self.uncertainty_id(),
        }
    }

    /// Refresh first. Rebind local views after `Full`, even if the session ID is unchanged.
    pub async fn observe(&mut self) -> Result<TargetObservation> {
        let outcome = self.sync().await?;
        Ok(TargetObservation {
            outcome,
            observation: self.observation()?,
        })
    }

    /// Capture the current local replica without network I/O.
    pub fn observation(&self) -> Result<terminal_engine::automation::Observation> {
        self.replica.observation()
    }

    /// Refresh the replica. On `Full`, rebind session-derived views and renderers.
    pub async fn sync(&mut self) -> Result<SyncOutcome> {
        let update = self.control.sync(self.replica.cursor()).await?;
        self.control.apply_update(&mut self.replica, update).await
    }

    /// Wait for one update; an empty replica first receives a full sync.
    pub async fn watch(&mut self) -> Result<SyncOutcome> {
        self.control.check_open()?;
        match self.replica.cursor() {
            None => self.sync().await,
            Some(_) if self.replica.is_complete() => Ok(SyncOutcome::Unchanged),
            Some(since) => {
                let update = self.control.watch(since).await?;
                self.control.apply_update(&mut self.replica, update).await
            }
        }
    }

    /// A pre-cancelled wait sends no request and preserves lease evidence.
    pub async fn sync_cancellable(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<Option<SyncOutcome>> {
        self.control.check_open()?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(None),
            result = self.sync() => result.map(Some),
        }
    }

    /// A cancelled subscription preserves the fixed attachment and lease evidence.
    pub async fn watch_cancellable(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<Option<SyncOutcome>> {
        self.control.check_open()?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(None),
            result = self.watch() => result.map(Some),
        }
    }

    /// Refresh after platform wake without reclaiming control or replaying input.
    pub async fn resume(&mut self) -> Result<SyncOutcome> {
        self.control.resume().await?;
        self.sync().await
    }

    /// Recover the same attachment read-only, retaining any uncertain input ID.
    pub async fn reconnect(&mut self) -> Result<SyncOutcome> {
        self.control.reconnect().await?;
        self.sync().await
    }

    pub async fn collaboration(&mut self) -> Result<crate::collaboration::Snapshot> {
        self.control.collaboration().await
    }

    pub async fn watch_collaboration(
        &mut self,
        since: Option<crate::collaboration::Cursor>,
    ) -> Result<crate::collaboration::Snapshot> {
        self.control.watch_collaboration(since).await
    }

    pub async fn collaborate(
        &mut self,
        command: crate::collaboration::Command,
    ) -> Result<crate::collaboration::Snapshot> {
        self.control.collaborate(command).await
    }

    pub async fn handoff(&mut self, participant: Uuid) -> Result<crate::collaboration::Snapshot> {
        self.control.handoff(participant).await
    }

    pub async fn history(&mut self, after: Option<u64>, limit: u32) -> Result<crate::History> {
        self.control.history(after, limit).await
    }

    pub async fn checkpoint(&mut self) -> Result<Vec<u8>> {
        self.control.checkpoint().await
    }

    pub async fn artifact_export(
        &mut self,
        kind: crate::artifact::Kind,
    ) -> Result<crate::artifact::Manifest> {
        self.control.artifact_export(kind).await
    }

    pub async fn artifact_range(
        &mut self,
        manifest: &crate::artifact::Manifest,
        offset: u64,
    ) -> Result<crate::artifact::Range> {
        self.control.artifact_range(manifest, offset).await
    }

    pub async fn claim(&mut self) -> Result<()> {
        self.control.claim().await
    }

    pub async fn release(&mut self) -> Result<()> {
        self.control.release().await
    }

    /// Generate one UUID; keep `uncertainty_id()` after a lost acknowledgement.
    pub async fn send(&mut self, text: &str) -> Result<(Uuid, InputStatus)> {
        self.control.send(text).await
    }

    /// Submit exactly once. Use a fresh ID for each intentional input.
    pub async fn input(&mut self, id: Uuid, bytes: Vec<u8>) -> Result<InputStatus> {
        self.control.input(id, bytes).await
    }

    pub async fn key(&mut self, id: Uuid, event: terminal_engine::KeyInput) -> Result<InputStatus> {
        self.control.key(id, event).await
    }

    /// Submit a caller-approved paste for the current bracketed mode.
    pub async fn paste(
        &mut self,
        id: Uuid,
        bytes: Vec<u8>,
        bracketed: bool,
    ) -> Result<InputStatus> {
        self.control.paste(id, bytes, bracketed).await
    }

    pub async fn mouse(
        &mut self,
        id: Uuid,
        event: terminal_engine::MouseInput,
    ) -> Result<InputStatus> {
        self.control.mouse(id, event).await
    }

    pub async fn focus(&mut self, id: Uuid, focused: bool) -> Result<InputStatus> {
        self.control.focus(id, focused).await
    }

    pub async fn resize(&mut self, columns: u32, rows: u32) -> Result<()> {
        self.control.resize(columns, rows).await
    }

    /// Query the preserved input ID. `Unknown` never permits replay.
    pub async fn receipt(&mut self, id: Uuid) -> Result<InputStatus> {
        self.control.receipt(id).await
    }

    /// Release device authority unconditionally, including authority received by handoff.
    /// This never closes a shared device endpoint. Retry after a failed close.
    pub async fn close(&mut self) -> Result<()> {
        self.control.close().await
    }
}

#[cfg(all(test, feature = "device"))]
mod device_tests;

#[cfg(test)]
#[tokio::test]
async fn observe_reports_full_refresh_before_returning_local_state() -> Result<()> {
    let host = crate::Host::from_commands(&[vec!["/bin/cat".into()]], Default::default())?;
    let target = Target::local(std::sync::Arc::new(host), crate::Access::ALL);
    let id = target.sessions().await?[0];
    let mut client = target.attach(id).await?;
    // Lose the local baseline while retaining the verified host attachment.
    client.replica = Replica::new();
    let first = client.observe().await?;
    assert_eq!(first.outcome, SyncOutcome::Full);
    let next = client.observe().await?;
    assert_eq!(next.outcome, SyncOutcome::Unchanged);
    assert_eq!(first.observation.session.id, next.observation.session.id);
    client.close().await
}
