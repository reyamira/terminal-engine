use super::{DeviceClient, EndpointId, Error, Result};
use crate::{device::DirectoryEntry, mobility::SessionRef, server::wait_expiry};
use futures_util::{Stream, stream};

/// Each event replaces or invalidates the entire visible set for exactly one host.
#[derive(Debug)]
#[non_exhaustive]
pub enum DirectoryUpdate {
    /// The host and broker authorized this view, not access to a terminal.
    Current(DirectoryEntry),
    /// Remove this view. A fresh lookup follows when the stream is polled again.
    Expired(EndpointId),
    /// Remove this view. No more requests will be sent to this host by this stream.
    Unavailable { host: EndpointId, error: Error },
}

impl DirectoryEntry {
    /// Convert this view to stable workspace identities, never to credentials.
    pub fn references(&self) -> impl Iterator<Item = SessionRef> + '_ {
        self.sessions.iter().map(|&session| SessionRef {
            owner: self.host,
            session,
        })
    }
}

// Each live watch holds one broker exchange. Leave room for other app operations.
const MAX_HOSTS: usize = 8;

enum Next {
    Lookup,
    Watch { since: [u8; 32], expires: u64 },
    End,
}

impl DeviceClient {
    /// Discover sessions on one to eight distinct, explicitly chosen hosts.
    /// Each host advances independently. Drop the stream to cancel all exchanges.
    /// No requests run in the background. If the consumer pauses, it must still
    /// honor the exclusive expiry on each previously delivered entry.
    pub fn discover_sessions<'a>(
        &'a self,
        hosts: &[EndpointId],
    ) -> Result<impl Stream<Item = DirectoryUpdate> + Send + Unpin + use<'a>> {
        if !(1..=MAX_HOSTS).contains(&hosts.len())
            || hosts
                .iter()
                .enumerate()
                .any(|(i, id)| hosts[..i].contains(id))
        {
            return Err(Error::Invalid(
                "discovery requires 1..=8 distinct hosts".into(),
            ));
        }
        Ok(stream::select_all(hosts.iter().copied().map(|host| {
            Box::pin(stream::unfold(Next::Lookup, move |next| async move {
                let result = match next {
                    Next::Lookup => self.directory(host).await,
                    Next::End => return None,
                    Next::Watch { since, expires } => tokio::select! {
                        biased;
                        _ = wait_expiry(Some(expires)) => {
                            return Some((DirectoryUpdate::Expired(host), Next::Lookup));
                        }
                        result = self.watch_after(host, since) => result,
                    },
                };
                Some(match result {
                    Ok(entry) => {
                        // Keep just the cursor, not a second copy of the session list.
                        let next = Next::Watch {
                            since: entry.cursor(),
                            expires: entry.expires,
                        };
                        (DirectoryUpdate::Current(entry), next)
                    }
                    Err(error) => (DirectoryUpdate::Unavailable { host, error }, Next::End),
                })
            }))
        })))
    }
}
