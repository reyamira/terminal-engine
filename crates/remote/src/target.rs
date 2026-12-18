//! One fixed session across a local host, direct QUIC and the device broker.
//! An embedded scheduler still needs its own service and pump loop. A supervisor
//! publishes its sessions through the same device API as any other publisher.
//! Every handle starts read-only. Never replay a write after cancellation or
//! disconnection: keep its UUID and query [`TargetClient::receipt`].
//!
//! Device leases belong to an application identity. Use one handle per app and
//! session; call [`TargetClient::close`] before dropping a device target.

mod backend;
pub use backend::{Target, TargetKind};

#[cfg(feature = "device")]
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

#[cfg(feature = "device")]
use crate::device::DeviceClient;
#[cfg(feature = "device")]
use crate::{EndpointAddr, SecretKey};
use crate::{
    EndpointId, Error, InputStatus, Replica, Request, Response, Result, SessionId, SyncOutcome,
    Uuid, validation::unexpected,
};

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

pub struct TargetClient {
    target: Target,
    uncertain_input: Option<Uuid>,
    session: SessionId,
    replica: Replica,
    lease: LeaseState,
    closed: bool,
}

impl TargetClient {
    #[cfg(feature = "device")]
    pub fn new(client: Arc<DeviceClient>, host: EndpointId, session: SessionId) -> Self {
        Self::bound(Target::device(client, host), session)
    }

    fn bound(target: Target, session: SessionId) -> Self {
        Self {
            target,
            uncertain_input: None,
            session,
            replica: Replica::new(),
            lease: LeaseState::Unclaimed,
            closed: false,
        }
    }

    #[cfg(feature = "device")]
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

    pub fn host(&self) -> Option<EndpointId> {
        self.target.host()
    }

    pub fn diagnostics(&self) -> TargetDiagnostics {
        TargetDiagnostics {
            kind: self.target.kind(),
            closed: self.closed,
            lease: self.lease,
            synchronized: self.replica.cursor().is_some(),
            exited: self.replica.is_exited(),
            output_drained: self.replica.output_drained(),
            uncertain_input: self.uncertain_input,
        }
    }

    /// Refresh first. Rebind local views on [`SyncOutcome::Full`], even if the
    /// host session ID has not changed. Use [`Self::observation`] to skip I/O.
    pub async fn observe(&mut self) -> Result<TargetObservation> {
        let outcome = self.sync().await?;
        Ok(TargetObservation {
            outcome,
            observation: self.observation()?,
        })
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

    /// A credential-free reference for network targets. Local hosts need an
    /// application-owned mapping to a stable owner key.
    pub fn session_ref(&self) -> Option<crate::mobility::SessionRef> {
        self.host().map(|owner| crate::mobility::SessionRef {
            owner,
            session: self.session,
        })
    }

    /// Read host-authoritative membership without acquiring writer authority.
    pub async fn collaboration(&mut self) -> Result<crate::collaboration::Snapshot> {
        let response = self.read_request(Request::Collaboration).await?;
        self.collaboration_response(response)
    }

    /// Wait on an independent room subscription. Dropping it never releases control.
    /// Local cancellation preserves lease evidence. Network cancellation remains
    /// conservative because the transport might have reconnected during the wait.
    pub async fn watch_collaboration(
        &mut self,
        since: Option<crate::collaboration::Cursor>,
    ) -> Result<crate::collaboration::Snapshot> {
        let request = Request::CollaborationWatch { since };
        let response = if self.target.kind() == TargetKind::Local {
            self.check_open()?;
            self.target.call(self.session, request).await?
        } else {
            self.read_request(request).await?
        };
        self.collaboration_response(response)
    }

    /// Change collaboration metadata. Any acquired writer authority still needs
    /// an explicit `claim` acknowledgement before this handle can send input.
    pub async fn collaborate(
        &mut self,
        command: crate::collaboration::Command,
    ) -> Result<crate::collaboration::Snapshot> {
        if matches!(command, crate::collaboration::Command::Handoff { .. }) {
            return Err(Error::Invalid(
                "use handoff to transfer writer authority".into(),
            ));
        }
        let previous = self.begin_read()?;
        // Metadata changes are not replayed. Cancellation can leave their outcome unknown.
        let result = self
            .target
            .call(self.session, Request::Collaborate(command))
            .await;
        let response = self.finish_read(previous, result)?;
        self.collaboration_response(response)
    }

    /// Atomically transfer the current writer to an attached participant.
    /// Failure or cancellation leaves uncertain evidence and never reclaims control.
    /// The successor explicitly calls `claim` to acknowledge its new authority.
    pub async fn handoff(&mut self, participant: Uuid) -> Result<crate::collaboration::Snapshot> {
        self.begin_write()?;
        let response = self
            .target
            .call(
                self.session,
                Request::Collaborate(crate::collaboration::Command::Handoff { participant }),
            )
            .await?;
        let snapshot = self.collaboration_response(response)?;
        if snapshot.writer != Some(participant) {
            return Err(unexpected());
        }
        self.target.reconnected();
        self.lease = LeaseState::Unclaimed;
        Ok(snapshot)
    }

    fn collaboration_response(
        &mut self,
        response: Response,
    ) -> Result<crate::collaboration::Snapshot> {
        let Response::Collaboration(snapshot) = response else {
            return Err(unexpected());
        };
        if snapshot.cursor.session != self.session {
            return Err(unexpected());
        }
        if self.lease == LeaseState::Held && snapshot.writer != Some(snapshot.you) {
            self.lease = LeaseState::Unclaimed;
        }
        Ok(snapshot)
    }

    /// Capture the current local replica without exposing mutable target identity.
    pub fn observation(&self) -> Result<terminal_engine::automation::Observation> {
        self.replica.observation()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Refresh after platform wake. Notify the direct endpoint when owned here.
    /// A new connection never restores a writer claim or repeats pending input.
    pub async fn resume(&mut self) -> Result<SyncOutcome> {
        let previous = self.begin_read()?;
        if let Some(client) = self.target.direct_client() {
            let result = client.resume().await;
            self.finish_read(previous, result)?;
        } else {
            self.lease = previous;
        }
        self.sync().await
    }

    /// Explicitly replace a direct connection and refresh the fixed attachment.
    /// Never reclaim a writer or repeat pending input. Brokers own their routes.
    pub async fn reconnect(&mut self) -> Result<SyncOutcome> {
        self.check_open()?;
        if self.lease == LeaseState::Held {
            self.lease = LeaseState::Uncertain;
        }
        if let Some(client) = self.target.direct_client() {
            client.reconnect().await?;
        }
        self.target.reconnected();
        self.sync().await
    }

    /// Refresh the replica. On `Full`, rebind session-derived views and renderers.
    pub async fn sync(&mut self) -> Result<SyncOutcome> {
        self.refresh(Request::Sync {
            since: self.replica.cursor(),
        })
        .await
    }

    /// Wait for one update; an empty replica first receives a full sync.
    /// Dropping the future cancels the wait without changing the target.
    pub async fn watch(&mut self) -> Result<SyncOutcome> {
        self.check_open()?;
        match self.replica.cursor() {
            None => self.sync().await,
            Some(_) if self.replica.is_complete() => Ok(SyncOutcome::Unchanged),
            Some(since) => self.refresh(Request::Watch { since }).await,
        }
    }

    /// Fetch command history only when the host has enabled and authorized it.
    pub async fn history(&mut self, after: Option<u64>, limit: u32) -> Result<crate::History> {
        match self.read_request(Request::History { after, limit }).await? {
            Response::History(page) => Ok(page),
            _ => Err(unexpected()),
        }
    }

    pub async fn checkpoint(&mut self) -> Result<Vec<u8>> {
        match self.read_request(Request::Checkpoint).await? {
            Response::Checkpoint(bytes) => Ok(bytes),
            _ => Err(unexpected()),
        }
    }

    /// Export a checkpoint or seal a previously authorized recording.
    pub async fn artifact_export(
        &mut self,
        kind: crate::artifact::Kind,
    ) -> Result<crate::artifact::Manifest> {
        match self.read_request(Request::Export { kind }).await? {
            Response::Export(manifest) => Ok(manifest),
            _ => Err(unexpected()),
        }
    }

    pub async fn artifact_range(
        &mut self,
        manifest: &crate::artifact::Manifest,
        offset: u64,
    ) -> Result<crate::artifact::Range> {
        let request = manifest.request_range(Some(self.session), offset)?;
        manifest.verified_range(self.read_request(request).await?)
    }

    async fn read_request(&mut self, request: Request) -> Result<Response> {
        let previous = self.begin_read()?;
        let result = self.target.call(self.session, request).await;
        self.finish_read(previous, result)
    }

    async fn refresh(&mut self, request: Request) -> Result<SyncOutcome> {
        let previous = self.begin_read()?;
        let result = match self.target.call(self.session, request).await {
            Ok(Response::Update(update)) => self.replica.apply(update),
            Ok(_) => Err(unexpected()),
            Err(error) => Err(error),
        };
        self.finish_read(previous, result)
    }

    /// Return `None` on cancellation; otherwise preserve the synchronization outcome.
    /// A cancellation already requested sends no request and preserves lease evidence.
    pub async fn sync_cancellable(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<Option<SyncOutcome>> {
        self.check_open()?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(None),
            result = self.sync() => result.map(Some),
        }
    }

    /// Return `None` on cancellation; otherwise preserve the synchronization outcome.
    /// Completion includes a full initial sync or an already complete replica.
    pub async fn watch_cancellable(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<Option<SyncOutcome>> {
        self.check_open()?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(None),
            result = self.watch() => result.map(Some),
        }
    }

    /// Explicitly acquire or reaffirm the application's writer lease.
    /// A broker refusal of an initial claim leaves nothing to release. Cancellation,
    /// a lost reply or a failed reaffirmation cannot establish that fact.
    pub async fn claim(&mut self) -> Result<()> {
        self.check_open()?;
        let initial = self.lease == LeaseState::Unclaimed;
        self.lease = LeaseState::Uncertain;
        let result = self.command(Request::Claim).await;
        self.target.reconnected();
        if initial
            && self.target.kind() == TargetKind::Device
            && matches!(result, Err(Error::Busy | Error::Denied))
        {
            self.lease = LeaseState::Unclaimed;
        }
        self.finish_write(result)
    }

    /// Retry release after uncertainty, including after a failed or cancelled close.
    /// A failed release never changes uncertain evidence into `Unclaimed`.
    pub async fn release(&mut self) -> Result<()> {
        if self.lease == LeaseState::Unclaimed {
            return Ok(());
        }
        self.lease = LeaseState::Uncertain;
        self.command(Request::Release).await?;
        self.lease = LeaseState::Unclaimed;
        Ok(())
    }

    /// Generate one UUID. An uncertain submission remains available in `diagnostics()`.
    pub async fn send(&mut self, text: &str) -> Result<(Uuid, InputStatus)> {
        if text.len() > crate::MAX_INPUT {
            return Err(Error::Invalid("input exceeds MAX_INPUT".into()));
        }
        let id = Uuid::new_v4();
        Ok((id, self.input(id, text.as_bytes().to_vec()).await?))
    }

    /// Submit exactly once. Use a fresh ID for each intentional input.
    pub async fn input(&mut self, id: Uuid, bytes: Vec<u8>) -> Result<InputStatus> {
        self.submit(id, Request::Input { id, bytes }).await
    }

    /// Encode once on the live host with its current keyboard modes.
    pub async fn key(&mut self, id: Uuid, event: terminal_engine::KeyInput) -> Result<InputStatus> {
        self.submit(id, Request::Key { id, event }).await
    }

    async fn submit(&mut self, id: Uuid, request: Request) -> Result<InputStatus> {
        self.begin_write()?;
        self.uncertain_input = Some(id);
        let result = self.status(request).await;
        if matches!(result, Ok(InputStatus::Accepted { .. })) {
            self.uncertain_input = None;
        }
        self.finish_write(result)
    }

    pub async fn resize(&mut self, columns: u32, rows: u32) -> Result<()> {
        self.begin_write()?;
        let result = self.command(Request::Resize { columns, rows }).await;
        self.finish_write(result)
    }

    /// Query evidence after uncertain input. `Unknown` never permits a replay.
    pub async fn receipt(&mut self, id: Uuid) -> Result<InputStatus> {
        let previous = self.begin_read()?;
        let result = self.status(Request::Receipt { id }).await;
        if self.uncertain_input == Some(id) && matches!(result, Ok(InputStatus::Accepted { .. })) {
            self.uncertain_input = None;
        }
        self.finish_read(previous, result)
    }
    async fn command(&self, request: Request) -> Result<()> {
        match self.target.call(self.session, request).await? {
            Response::Ok => Ok(()),
            _ => Err(unexpected()),
        }
    }

    async fn status(&self, request: Request) -> Result<InputStatus> {
        match self.target.call(self.session, request).await? {
            Response::Input(status) => Ok(status),
            _ => Err(unexpected()),
        }
    }

    /// Reject further work, then release this application's writer, including a handoff.
    /// This never closes the shared raw client or another target's endpoint.
    /// Call again after failure to retry release. Drop does not perform network work.
    pub async fn close(&mut self) -> Result<()> {
        self.closed = true;
        if self.target.kind() == TargetKind::Device {
            // A host handoff can grant authority without changing this handle's evidence.
            self.lease = LeaseState::Uncertain;
            return self.release().await;
        }
        self.lease = LeaseState::Uncertain;
        self.target.disconnect().await;
        self.lease = LeaseState::Unclaimed;
        Ok(())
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
        if result.is_ok() && !self.target.reconnected() {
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
