//! Native path events and privacy-safe transport snapshots.

use futures_util::StreamExt;
use iroh::{
    Endpoint, Watcher,
    endpoint::{Connection, PathEventStream},
};
use tokio::sync::watch;

use super::{Client, ClientPath, RouteHealth, RouteKind};
use crate::Result;

impl Client {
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
                    "capabilities": (["physical_key", "artifacts", "visible_view", "connection_replacement", "files", "artifact_blobs", "semantic_snapshot", "semantic_subscription"]
                        .into_iter().filter(|name| live.protocol.capabilities.supports(name)).collect::<Vec<_>>()),
                })),
                state.live.as_ref().map(|live| route_snapshot(&self.inner.endpoint, &live.connection)),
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
            &self.connection().await?,
        ))
    }

    /// Updates follow Iroh path and relay events. No timer discovers changes.
    /// The stream publishes disconnection, then ends; resubscribe after reconnect.
    pub async fn subscribe_route_health(&self) -> Result<watch::Receiver<RouteHealth>> {
        let connection = self.connection().await?;
        let endpoint = self.inner.endpoint.clone();
        let (sender, receiver) = watch::channel(route_snapshot(&endpoint, &connection));
        tokio::spawn(async move {
            let mut paths = connection.paths_stream();
            let mut relays = endpoint.home_relay_status();
            loop {
                // Subscribe before resampling: a change can precede the first task poll.
                sender.send_if_modified(|previous| {
                    let current = route_snapshot(&endpoint, &connection);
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
            sender.send_replace(route_snapshot(&endpoint, &connection));
        });
        Ok(receiver)
    }
}

fn route_snapshot(endpoint: &Endpoint, connection: &Connection) -> RouteHealth {
    let relays = endpoint.home_relay_status().get();
    let mut health = RouteHealth {
        connected: connection.close_reason().is_none(),
        home_relays: relays.len(),
        connected_home_relays: relays.iter().filter(|relay| relay.is_connected()).count(),
        failed_home_relays: relays
            .iter()
            .filter(|relay| relay.last_error().is_some())
            .count(),
        ..RouteHealth::default()
    };
    for path in connection.paths().iter() {
        health.direct_paths += usize::from(path.is_ip());
        health.relay_paths += usize::from(path.is_relay());
        if health.connected && path.is_selected() {
            health.selected = if path.is_ip() {
                Some(RouteKind::Direct)
            } else if path.is_relay() {
                Some(RouteKind::Relay)
            } else {
                None
            };
            health.selected_rtt_micros = Some(path.rtt().as_micros().min(u64::MAX as u128) as u64);
        }
    }
    health
}
