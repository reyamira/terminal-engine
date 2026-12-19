//! Fixed-session transport and delivery authority, without a UI replica.

use super::{LeaseState, Target, TargetKind};
use crate::{
    Cursor, EndpointId, Error, InputStatus, Request, Response, Result, SessionId, Update, Uuid,
    validation::unexpected,
};
#[cfg(feature = "device")]
use crate::{EndpointAddr, SecretKey, device::DeviceClient};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// One owned attachment. This is the shared authority path for replica and worker clients.
/// No terminal replica or platform-bound UI object is stored here.
pub struct TargetControl {
    target: Arc<Target>,
    uncertain_input: Option<Uuid>,
    session: SessionId,
    pub(super) lease: LeaseState,
    closed: bool,
    stop: CancellationToken,
}

impl TargetControl {
    pub(super) fn bound(target: Target, session: SessionId) -> Self {
        Self {
            target: Arc::new(target),
            uncertain_input: None,
            session,
            lease: LeaseState::Unclaimed,
            closed: false,
            stop: CancellationToken::new(),
        }
    }

    /// Subscribe on the same attachment without borrowing its command authority.
    pub fn reader(&self) -> super::TargetReader {
        super::TargetReader::new(
            Arc::downgrade(&self.target),
            self.session,
            self.stop.clone(),
        )
    }

    pub fn kind(&self) -> TargetKind {
        self.target.kind()
    }

    /// The last unacknowledged input ID. Keep it across reconnection and query its receipt.
    pub fn uncertainty_id(&self) -> Option<Uuid> {
        self.uncertain_input
    }

    /// Fetch an update for a caller-owned replica without acquiring control.
    pub async fn sync(&mut self, since: Option<Cursor>) -> Result<Update> {
        super::reader::validate_cursor(self.session, since)?;
        let response = self.read_request(Request::Sync { since }).await?;
        super::reader::update_response(self.session, response)
    }

    /// Fetch acquired images before applying an update to a caller-owned replica.
    pub async fn apply_update(
        &self,
        replica: &mut crate::Replica,
        update: Update,
    ) -> Result<crate::SyncOutcome> {
        self.check_open()?;
        super::reader::validate_cursor(self.session, Some(update.cursor))?;
        let Some(plan) = replica.image_plan(&update) else {
            return replica.apply(update);
        };
        match self
            .target
            .images(self.session, plan, replica.image_cache())
            .await
        {
            Ok(records) => replica.apply_image_records(update, records),
            Err(error) => {
                replica.invalidate();
                Err(error)
            }
        }
    }

    /// Wait on an independent subscription. Dropping this future preserves lease evidence.
    pub async fn watch(&mut self, since: Cursor) -> Result<Update> {
        self.check_open()?;
        super::reader::validate_cursor(self.session, Some(since))?;
        let previous = self.lease();
        let result = self
            .target
            .call(self.session, Request::Watch { since })
            .await;
        let response = self.finish_read_checked(previous, result).await?;
        super::reader::update_response(self.session, response)
    }

    /// Notify an owned endpoint after platform wake. Recovered connections stay read-only.
    pub async fn resume(&mut self) -> Result<()> {
        let previous = self.begin_read()?;
        if let Some(client) = self.target.direct_client() {
            let result = client.resume().await;
            self.finish_read(previous, result)?;
        } else if self.target.kind() == TargetKind::Device {
            self.reconnect().await?;
        } else {
            self.lease = previous;
        }
        Ok(())
    }

    /// Explicitly recover this attachment without restoring a writer or replaying input.
    /// Success establishes read-only authority and preserves any uncertain input ID.
    pub async fn reconnect(&mut self) -> Result<()> {
        self.check_open()?;
        self.lease = LeaseState::Uncertain;
        if let Some(client) = self.target.direct_client() {
            client.reconnect().await?;
        } else {
            // Validate first: the broker can restore a lost attachment read-only.
            // Then release authority that may have arrived through a healthy handoff.
            match self
                .target
                .call(
                    self.session,
                    Request::Attach {
                        session: self.session,
                    },
                )
                .await?
            {
                Response::Attached(session) if session == self.session => {}
                _ => return Err(unexpected()),
            }
            self.command(Request::Release).await?;
        }
        self.target.reconnected();
        self.lease = LeaseState::Unclaimed;
        Ok(())
    }

    #[cfg(feature = "device")]
    pub fn new(client: Arc<DeviceClient>, host: EndpointId, session: SessionId) -> Self {
        Self::bound(Target::device(client, host), session)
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

    pub fn session_id(&self) -> SessionId {
        self.session
    }

    pub fn lease(&self) -> LeaseState {
        if self.lease == LeaseState::Held && self.target.has_reconnected() {
            LeaseState::Uncertain
        } else {
            self.lease
        }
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
        let previous = self.begin_read()?;
        let result = self.target.call(self.session, Request::Collaboration).await;
        let response = self.finish_read(previous, result)?;
        self.collaboration_response(response)
    }

    /// Wait on an independent room subscription. Dropping it preserves lease evidence.
    pub async fn watch_collaboration(
        &mut self,
        since: Option<crate::collaboration::Cursor>,
    ) -> Result<crate::collaboration::Snapshot> {
        let request = Request::CollaborationWatch { since };
        self.check_open()?;
        let previous = self.lease();
        let result = self.target.call(self.session, request).await;
        let response = self.finish_read(previous, result)?;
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
        self.observe_collaboration(&snapshot)?;
        Ok(snapshot)
    }

    /// Apply revocation evidence. A room snapshot never acquires writer authority.
    pub fn observe_collaboration(
        &mut self,
        snapshot: &crate::collaboration::Snapshot,
    ) -> Result<()> {
        if snapshot.cursor.session != self.session {
            return Err(unexpected());
        }
        if snapshot.writer != Some(snapshot.you) {
            self.lease = LeaseState::Unclaimed;
        }
        Ok(())
    }

    #[cfg(feature = "driver")]
    pub(crate) fn collaboration_unsupported(&mut self) {
        if self.lease() == LeaseState::Held {
            self.lease = LeaseState::Uncertain;
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed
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
        self.finish_read_checked(previous, result).await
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
            && (matches!(result, Err(Error::WriterOwned))
                || (self.target.kind() == TargetKind::Device
                    && matches!(result, Err(Error::Busy | Error::Denied))))
        {
            self.lease = LeaseState::Unclaimed;
        }
        self.finish_write(result)
    }

    /// Retry release after uncertainty, including after a failed or cancelled close.
    /// A failed release never changes uncertain evidence into `Unclaimed`.
    pub async fn release(&mut self) -> Result<()> {
        if self.lease == LeaseState::Unclaimed && self.target.kind() != TargetKind::Device {
            return Ok(());
        }
        self.lease = LeaseState::Uncertain;
        self.command(Request::Release).await?;
        self.lease = LeaseState::Unclaimed;
        Ok(())
    }

    /// Generate one UUID. An uncertain submission remains available in `uncertainty_id()`.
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

    /// Submit bytes after the caller approves this paste for the current bracketed mode.
    pub async fn paste(
        &mut self,
        id: Uuid,
        bytes: Vec<u8>,
        bracketed: bool,
    ) -> Result<InputStatus> {
        self.submit(
            id,
            Request::Paste {
                id,
                bytes,
                approved: true,
                bracketed,
            },
        )
        .await
    }

    pub async fn mouse(
        &mut self,
        id: Uuid,
        event: terminal_engine::MouseInput,
    ) -> Result<InputStatus> {
        self.submit(id, Request::Mouse { id, event }).await
    }

    pub async fn focus(&mut self, id: Uuid, focused: bool) -> Result<InputStatus> {
        self.submit(id, Request::Focus { id, focused }).await
    }

    /// Encode once on the live host with its current keyboard modes.
    pub async fn key(&mut self, id: Uuid, event: terminal_engine::KeyInput) -> Result<InputStatus> {
        self.submit(id, Request::Key { id, event }).await
    }

    async fn submit(&mut self, id: Uuid, request: Request) -> Result<InputStatus> {
        self.begin_write()?;
        let previous = self.uncertain_input.replace(id);
        let result = self.status(request).await;
        match &result {
            Ok(InputStatus::Accepted { .. }) => {
                self.uncertain_input = previous.filter(|previous| *previous != id);
            }
            Err(Error::Uncertain(_) | Error::Disconnected(_) | Error::Io(_))
            | Ok(InputStatus::Unknown) => {}
            Err(_) => self.uncertain_input = previous,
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
        let result = self.finish_read_checked(previous, result).await;
        if self.uncertain_input == Some(id) && matches!(result, Ok(InputStatus::Accepted { .. })) {
            self.uncertain_input = None;
        }
        result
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
        self.stop.cancel();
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

    pub(super) fn check_open(&self) -> Result<()> {
        if self.closed {
            return Err(Error::Disconnected("target client closed".into()));
        }
        Ok(())
    }

    fn begin_read(&mut self) -> Result<LeaseState> {
        self.check_open()?;
        let previous = self.lease();
        if previous == LeaseState::Held {
            // A cancelled or failed read might have reconnected the broker transport.
            self.lease = LeaseState::Uncertain;
        }
        Ok(previous)
    }

    fn finish_read<T>(&mut self, previous: LeaseState, result: Result<T>) -> Result<T> {
        let reconnected = self.target.reconnected();
        self.lease = if previous == LeaseState::Held && (result.is_err() || reconnected) {
            LeaseState::Uncertain
        } else {
            previous
        };
        result
    }

    async fn finish_read_checked<T>(
        &mut self,
        previous: LeaseState,
        result: Result<T>,
    ) -> Result<T> {
        if result.is_ok()
            && previous == LeaseState::Held
            && self.target.kind() == TargetKind::Device
        {
            self.lease = LeaseState::Uncertain;
            // A successful broker read does not prove that its old writer survived recovery.
            let response = match self.target.call(self.session, Request::Collaboration).await {
                Ok(response) => response,
                Err(Error::Engine(error))
                    if error.kind() == terminal_engine::ErrorKind::Unsupported =>
                {
                    return result;
                }
                Err(error) => return Err(error),
            };
            let snapshot = self.collaboration_response(response)?;
            if snapshot.writer != Some(snapshot.you) {
                return result;
            }
        }
        self.finish_read(previous, result)
    }

    fn begin_write(&mut self) -> Result<()> {
        self.check_open()?;
        if self.lease() != LeaseState::Held {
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

impl Drop for TargetControl {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[cfg(test)]
mod tests;
