#[cfg(feature = "directory")]
mod feed;
#[cfg(feature = "directory")]
pub use feed::DirectoryUpdate;

use std::collections::HashMap;

use super::{Control, DeviceClient};
use crate::{
    EndpointId, Error, InputStatus, Replica, Request, Response, Result, SessionId, SyncOutcome,
    Uuid,
};

use crate::validation::{self, unexpected};

impl DeviceClient {
    /// Hosts available through this application's local device grant.
    pub async fn hosts(&self) -> Result<HashMap<EndpointId, String>> {
        self.request(Control::Hosts).await
    }

    pub async fn sessions(&self, host: EndpointId) -> Result<Vec<SessionId>> {
        match self.remote(host, None, Request::List).await? {
            Response::Sessions(sessions) => Ok(sessions),
            _ => Err(unexpected()),
        }
    }

    /// Send one request without replaying it or changing another call's attachment.
    pub async fn remote(
        &self,
        host: EndpointId,
        session: Option<SessionId>,
        request: Request,
    ) -> Result<Response> {
        let expected = validation::Expected::new(session, &request)?;
        let safe = request.is_safe_read();
        let response = self
            .request(Control::Remote {
                host,
                session,
                request,
            })
            .await?;
        expected.validate_call(session, response, safe)
    }

    /// Apply retained changes, or a full checkpoint when the host's journal has a gap.
    /// A replica already bound to another session is rejected without changing it.
    /// Recreate local views after [`SyncOutcome::Full`].
    pub async fn sync(
        &self,
        host: EndpointId,
        session: SessionId,
        replica: &mut Replica,
    ) -> Result<SyncOutcome> {
        let since = replica_cursor(session, replica)?;
        self.receive(host, session, replica, Request::Sync { since })
            .await
    }

    /// Wait for one terminal change. An empty replica first receives a full sync.
    pub async fn watch(
        &self,
        host: EndpointId,
        session: SessionId,
        replica: &mut Replica,
    ) -> Result<SyncOutcome> {
        let Some(since) = replica_cursor(session, replica)? else {
            return self.sync(host, session, replica).await;
        };
        if replica.is_complete() {
            return Ok(SyncOutcome::Unchanged);
        }
        self.receive(host, session, replica, Request::Watch { since })
            .await
    }

    async fn receive(
        &self,
        host: EndpointId,
        session: SessionId,
        replica: &mut Replica,
        request: Request,
    ) -> Result<SyncOutcome> {
        match self.remote(host, Some(session), request).await? {
            Response::Update(update) => {
                let Some(plan) = replica.image_plan(&update) else {
                    return replica.apply(update);
                };
                match self
                    .images(host, session, plan, replica.image_cache())
                    .await
                {
                    Ok(records) => replica.apply_image_records(update, records),
                    Err(error) => {
                        replica.invalidate();
                        Err(error)
                    }
                }
            }
            _ => Err(unexpected()),
        }
    }

    /// Use a fresh ID for each intentional write. Query `receipt` after uncertainty.
    pub async fn input(
        &self,
        host: EndpointId,
        session: SessionId,
        id: Uuid,
        bytes: Vec<u8>,
    ) -> Result<InputStatus> {
        match self
            .remote(host, Some(session), Request::Input { id, bytes })
            .await?
        {
            Response::Input(status) => Ok(status),
            _ => Err(unexpected()),
        }
    }

    /// Missing receipt evidence does not establish that an input was lost.
    pub async fn receipt(
        &self,
        host: EndpointId,
        session: SessionId,
        id: Uuid,
    ) -> Result<InputStatus> {
        match self
            .remote(host, Some(session), Request::Receipt { id })
            .await?
        {
            Response::Input(status) => Ok(status),
            _ => Err(unexpected()),
        }
    }

    pub async fn claim(&self, host: EndpointId, session: SessionId) -> Result<()> {
        self.command(host, session, Request::Claim).await
    }

    pub async fn release(&self, host: EndpointId, session: SessionId) -> Result<()> {
        self.command(host, session, Request::Release).await
    }

    pub async fn resize(
        &self,
        host: EndpointId,
        session: SessionId,
        columns: u32,
        rows: u32,
    ) -> Result<()> {
        self.command(host, session, Request::Resize { columns, rows })
            .await
    }

    async fn command(&self, host: EndpointId, session: SessionId, request: Request) -> Result<()> {
        match self.remote(host, Some(session), request).await? {
            Response::Ok => Ok(()),
            _ => Err(unexpected()),
        }
    }

    /// Fetch the host's current private session directory through local authorization.
    #[cfg(feature = "directory")]
    pub async fn directory(&self, host: EndpointId) -> Result<super::DirectoryEntry> {
        self.directory_request(host, Control::Directory { host })
            .await
    }

    /// Wait for visible membership or grant changes. Dropping this future cancels
    /// the wait. The previous entry identifies a view, never a credential.
    #[cfg(feature = "directory")]
    pub async fn watch_directory(
        &self,
        previous: &super::DirectoryEntry,
    ) -> Result<super::DirectoryEntry> {
        self.watch_after(previous.host, previous.cursor()).await
    }

    #[cfg(feature = "directory")]
    async fn watch_after(
        &self,
        host: EndpointId,
        since: [u8; 32],
    ) -> Result<super::DirectoryEntry> {
        self.directory_request(host, Control::WatchDirectory { host, since })
            .await
    }

    #[cfg(feature = "directory")]
    async fn directory_request(
        &self,
        host: EndpointId,
        command: Control,
    ) -> Result<super::DirectoryEntry> {
        let entry: super::DirectoryEntry = self.request(command).await?;
        if entry.host != host || entry.expires <= super::now() {
            return Err(Error::Invalid("invalid or expired directory entry".into()));
        }
        Ok(entry)
    }
}

fn replica_cursor(session: SessionId, replica: &Replica) -> Result<Option<crate::Cursor>> {
    let cursor = replica.cursor();
    if cursor.is_some_and(|cursor| cursor.session != session) {
        return Err(Error::Invalid("replica belongs to another session".into()));
    }
    Ok(cursor)
}
