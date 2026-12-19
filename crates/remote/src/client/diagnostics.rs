//! Native path events and privacy-safe transport snapshots.

use futures_util::StreamExt;
use iroh::{Watcher, endpoint::PathEventStream};
use tokio::sync::watch;

use super::{Client, ClientPath, RouteHealth};
use crate::Result;

mod events;
mod stats;
mod subscription;
pub use events::TransportEvent;
pub use stats::{PathSnapshot, PathStats};
use stats::{path_snapshots, route_snapshot};

impl Client {
    /// Local content-free typed evidence. Never waits behind an outstanding
    /// command and never sends a request or changes remote authority.
    pub fn telemetry(&self) -> crate::telemetry::ConnectionSnapshot {
        let state = self.inner.state.try_lock().ok();
        let live = state.as_ref().and_then(|state| state.live.as_ref());
        let commands = self
            .inner
            .evidence
            .try_lock()
            .ok()
            .map(|evidence| command_snapshot(&evidence));
        crate::telemetry::ConnectionSnapshot {
            lifecycle: self.lifecycle().into(),
            generation: self.generation(),
            transport_snapshot_available: state.is_some(),
            protocol_version: live.map(|live| live.protocol.version),
            legacy_protocol: live.map(|live| live.protocol.legacy),
            route: live.map(|live| route_snapshot(&self.inner.endpoint, Some(&live.connection))),
            commands,
        }
    }

    pub async fn paths(&self) -> Result<Vec<ClientPath>> {
        let connection = self.connection().await?;
        Ok(connection
            .paths()
            .iter()
            .map(|path| ClientPath {
                remote: path.remote_addr().clone(),
                selected: path.is_selected(),
                direct: path.is_ip(),
                rtt: path.rtt(),
            })
            .collect())
    }

    /// Privacy-safe per-path QUIC measurements. No address or stable path ID is exposed.
    /// Counters are sampled on demand; the method does not send any network request.
    pub async fn path_stats(&self) -> Result<Vec<PathSnapshot>> {
        Ok(path_snapshots(&self.connection().await?))
    }

    /// Native path events include migration, closure, and lag notifications.
    /// This stream ends on connection loss; subscribe again after reconnecting.
    pub async fn path_events(&self) -> Result<PathEventStream> {
        Ok(self.connection().await?.path_events())
    }

    /// Shareable diagnostics contain no identities, addresses, URLs, or raw errors.
    pub async fn diagnostics(&self) -> serde_json::Value {
        // Do not wait behind an outstanding command to inspect its delivery evidence.
        let snapshot = self.inner.state.try_lock().ok().map(|state| {
            (
                state.live.as_ref().map(|live| serde_json::json!({
                    "version": live.protocol.version,
                    "legacy": live.protocol.legacy,
                    "capabilities": (["physical_key", "artifacts", "visible_view", "connection_replacement", "files", "artifact_blobs", "semantic_snapshot", "semantic_subscription", "collaboration"]
                        .into_iter().filter(|name| live.protocol.capabilities.supports(name)).collect::<Vec<_>>()),
                })),
                state.live.as_ref().map(|live| route_snapshot(&self.inner.endpoint, Some(&live.connection))),
            )
        });
        let available = snapshot.is_some();
        let (protocol, routes) = snapshot.unwrap_or_default();
        serde_json::json!({
            "lifecycle": format!("{:?}", self.lifecycle()),
            "generation": self.generation(),
            "transport_snapshot_available": available,
            "protocol": protocol,
            "route": routes,
            "commands": self.inner.evidence.lock().unwrap().clone(),
        })
    }

    pub async fn route_health(&self) -> Result<RouteHealth> {
        Ok(route_snapshot(
            &self.inner.endpoint,
            Some(&self.connection().await?),
        ))
    }

    /// Updates follow Iroh path and relay events. No timer discovers changes.
    /// The stream publishes disconnection, then ends; resubscribe after reconnect.
    pub async fn subscribe_route_health(&self) -> Result<watch::Receiver<RouteHealth>> {
        let connection = self.connection().await?;
        let endpoint = self.inner.endpoint.clone();
        let (sender, receiver) = watch::channel(route_snapshot(&endpoint, Some(&connection)));
        tokio::spawn(async move {
            let mut paths = connection.paths_stream();
            let mut relays = endpoint.home_relay_status();
            loop {
                // Subscribe before resampling: a change can precede the first task poll.
                sender.send_if_modified(|previous| {
                    let current = route_snapshot(&endpoint, Some(&connection));
                    if *previous == current {
                        return false;
                    }
                    *previous = current;
                    true
                });
                tokio::select! {
                    _ = sender.closed() => return,
                    _ = endpoint.closed() => break,
                    _ = connection.closed() => break,
                    update = paths.next() => {
                        if update.is_none() { break; }
                    },
                    update = relays.updated() => {
                        if update.is_err() { break; }
                    },
                }
            }
            sender.send_replace(route_snapshot(&endpoint, Some(&connection)));
        });
        Ok(receiver)
    }
}

fn command_snapshot(evidence: &super::CommandEvidence) -> crate::telemetry::CommandSnapshot {
    crate::telemetry::CommandSnapshot {
        attached: evidence.attached,
        writer: evidence.writer,
        input: evidence.input.as_ref().map(|input| input.state),
    }
}

#[cfg(test)]
mod telemetry_tests {
    use super::*;
    use crate::{DeliveryEvidence, DeliveryState, Uuid, WriterEvidence};

    #[test]
    fn command_telemetry_omits_input_identity_but_preserves_uncertainty() {
        let private_id = Uuid::new_v4();
        let evidence = super::super::CommandEvidence {
            attached: true,
            writer: WriterEvidence::Uncertain,
            input: Some(DeliveryEvidence {
                id: private_id,
                state: DeliveryState::Uncertain,
            }),
        };
        let snapshot = command_snapshot(&evidence);
        assert_eq!(snapshot.input, Some(DeliveryState::Uncertain));
        assert_eq!(snapshot.writer, WriterEvidence::Uncertain);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains(&private_id.to_string()));
    }
}
