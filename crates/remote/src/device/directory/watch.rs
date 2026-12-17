//! A notification is only a hint. The receiving service makes a fresh signed
//! directory request before returning any data, including after a grant change.
use super::{DirectoryEntry, EndpointId, Result, Runtime, SessionId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub(in crate::device) struct Wait {
    since: [u8; 32],
    scope: Option<[u8; 32]>,
}

impl Wait {
    pub(in crate::device) fn new(
        host: EndpointId,
        since: [u8; 32],
        scope: Option<SessionId>,
    ) -> Self {
        // Local application grants need not belong to this host. Do not send
        // an unrelated session UUID to every host the application can query.
        Self {
            since,
            scope: scope.map(|id| cursor(host, &[id])),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(in crate::device) enum Wake {
    Refresh,
    Busy,
}

impl DirectoryEntry {
    /// Identifies the visible set, excluding the signed record's renewal time.
    pub fn cursor(&self) -> [u8; 32] {
        cursor(self.host, &self.sessions)
    }
}

fn cursor(host: EndpointId, sessions: &[SessionId]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("terminal-engine directory membership v1");
    hash.update(host.as_bytes());
    serde_json::to_writer(&mut hash, sessions).expect("serializing UUIDs to a hash");
    *hash.finalize().as_bytes()
}

impl Runtime {
    pub(in crate::device) async fn directory_changed(
        &self,
        recipient: EndpointId,
        wait: Wait,
    ) -> Result<()> {
        // Subscribe before reading. The original grant token is never reused,
        // even if the owner revokes and immediately re-enrolls this peer.
        let end = self.server.grant_end(recipient)?;
        let mut membership = self.server.membership();
        let mut published = self.server.published();
        loop {
            membership.borrow_and_update();
            published.borrow_and_update();
            let (mut entry, grant) = self.directory_entry(recipient).await?;
            // The local app filter can narrow but cannot expand the peer's grant.
            if let Some(scope) = wait.scope {
                entry
                    .sessions
                    .retain(|id| cursor(entry.host, &[*id]) == scope);
            }
            if entry.cursor() != wait.since {
                return Ok(());
            }
            tokio::select! {
                _ = end.cancelled() => return Ok(()),
                _ = crate::server::wait_expiry(grant.expires) => return Ok(()),
                result = membership.changed() => if result.is_err() { return Ok(()); },
                result = published.changed() => if result.is_err() { return Ok(()); },
            }
        }
    }
}
