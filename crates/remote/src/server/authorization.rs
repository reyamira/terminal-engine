use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

/// A changed grant terminates old connections even if a peer is immediately re-added.
#[derive(Clone)]
pub(super) struct Grant {
    pub(super) access: Access,
    pub(super) session: Option<SessionId>,
    pub(super) expires: Option<u64>,
    pub(super) end: CancellationToken,
}

impl Grant {
    pub(super) fn unlimited(access: Access) -> Self {
        Self {
            access,
            session: None,
            expires: None,
            end: CancellationToken::new(),
        }
    }

    pub(super) fn valid(&self) -> bool {
        !self.end.is_cancelled() && unexpired(self.expires)
    }

    pub(super) fn authorize(&self, request: &Request) -> Result<()> {
        if !self.valid() {
            return Err(Error::Denied);
        }
        match request {
            Request::Attach { session } if self.session.is_some_and(|scope| scope != *session) => {
                Err(Error::Denied)
            }
            Request::Semantic | Request::SemanticWatch { .. } if !self.access.history => {
                Err(Error::Denied)
            }
            Request::Upload { .. } | Request::Download { .. }
                if self.session.is_some() || !self.access.files =>
            {
                Err(Error::Denied)
            }
            _ => Ok(()),
        }
    }

    pub(super) async fn expired(&self) {
        wait_expiry(self.expires).await
    }
}

pub(crate) async fn wait_expiry(expires: Option<u64>) {
    match expires {
        Some(expires) => {
            let elapsed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let remaining = Duration::from_secs(expires).saturating_sub(elapsed);
            match tokio::time::Instant::now().checked_add(remaining) {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                // No representable process lifetime can reach this expiry.
                None => std::future::pending::<()>().await,
            }
        }
        None => std::future::pending::<()>().await,
    }
}

#[cfg(feature = "device")]
impl From<crate::device::Grant> for Grant {
    fn from(grant: crate::device::Grant) -> Self {
        Self {
            access: grant.access,
            session: grant.session,
            expires: grant.expires,
            end: CancellationToken::new(),
        }
    }
}

pub(super) fn unexpired(expires: Option<u64>) -> bool {
    expires.is_none_or(|expires| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            < expires
    })
}
