use std::sync::Weak;
use tokio_util::sync::CancellationToken;

use super::Target;
use crate::{Cursor, Error, Request, Response, Result, SessionId, Update, validation::unexpected};

/// A cloneable subscription view of one fixed attachment, without writer authority.
/// Closing or dropping the owner cancels its readers. Dropping a reader never releases control.
#[derive(Clone)]
pub struct TargetReader {
    target: Weak<Target>,
    session: SessionId,
    stop: CancellationToken,
}

impl TargetReader {
    pub(super) fn new(target: Weak<Target>, session: SessionId, stop: CancellationToken) -> Self {
        Self {
            target,
            session,
            stop,
        }
    }

    pub fn session_id(&self) -> SessionId {
        self.session
    }

    pub async fn sync(&self, since: Option<Cursor>) -> Result<Update> {
        validate_cursor(self.session, since)?;
        update_response(self.session, self.call(Request::Sync { since }).await?)
    }

    pub async fn watch(&self, since: Cursor) -> Result<Update> {
        validate_cursor(self.session, Some(since))?;
        update_response(self.session, self.call(Request::Watch { since }).await?)
    }

    pub async fn collaboration(&self) -> Result<crate::collaboration::Snapshot> {
        self.room_response(self.call(Request::Collaboration).await?)
    }

    pub async fn watch_collaboration(
        &self,
        since: Option<crate::collaboration::Cursor>,
    ) -> Result<crate::collaboration::Snapshot> {
        if since.is_some_and(|cursor| cursor.session != self.session) {
            return Err(Error::Invalid(
                "collaboration cursor belongs to another session".into(),
            ));
        }
        self.room_response(self.call(Request::CollaborationWatch { since }).await?)
    }

    fn room_response(&self, response: Response) -> Result<crate::collaboration::Snapshot> {
        match response {
            Response::Collaboration(snapshot) if snapshot.cursor.session == self.session => {
                Ok(snapshot)
            }
            _ => Err(unexpected()),
        }
    }

    async fn call(&self, request: Request) -> Result<Response> {
        let target = self.target.upgrade().ok_or_else(closed)?;
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err(closed()),
            result = target.call(self.session, request) => result,
        }
    }
}

pub(super) fn validate_cursor(session: SessionId, since: Option<Cursor>) -> Result<()> {
    if since.is_some_and(|cursor| cursor.session != session) {
        return Err(Error::Invalid("cursor belongs to another session".into()));
    }
    Ok(())
}

pub(super) fn update_response(session: SessionId, response: Response) -> Result<Update> {
    match response {
        Response::Update(update) if update.cursor.session == session => Ok(update),
        _ => Err(unexpected()),
    }
}

fn closed() -> Error {
    Error::Disconnected("target reader closed".into())
}
