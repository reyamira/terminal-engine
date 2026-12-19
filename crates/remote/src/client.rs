use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::FutureExt;
use iroh::{Endpoint, EndpointAddr, EndpointId, TransportAddr, endpoint::Connection};
use serde::Serialize;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Request, Result,
    network::{self, Wire},
};

mod config;
pub use config::ClientConfig;
mod commands;
mod connection;
mod diagnostics;
pub use diagnostics::{PathSnapshot, PathStats, TransportEvent};
mod images;

/// The transport lifecycle. Reconnection never restores writer authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    Connected,
    Reconnecting,
    Disconnected,
    Closed,
}

/// Sensitive native route details. Use `route_health` for shareable diagnostics.
#[derive(Clone, Debug)]
pub struct ClientPath {
    pub remote: TransportAddr,
    pub selected: bool,
    pub direct: bool,
    pub rtt: Duration,
}

/// Route class without local addresses, peer addresses, or relay URLs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    Direct,
    Relay,
}

/// Privacy-safe snapshot. Counts describe observed paths, not guaranteed reachability.
/// Iroh selects one transmission path; this API does not stripe or duplicate commands.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RouteHealth {
    pub connected: bool,
    pub direct_paths: usize,
    pub relay_paths: usize,
    pub selected: Option<RouteKind>,
    pub selected_rtt_micros: Option<u64>,
    pub home_relays: usize,
    pub connected_home_relays: usize,
    pub failed_home_relays: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriterEvidence {
    #[default]
    Unclaimed,
    Claimed,
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Accepted,
    Rejected,
    Uncertain,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeliveryEvidence {
    pub id: crate::Uuid,
    pub state: DeliveryState,
}

#[derive(Clone, Debug, Default, Serialize)]
struct CommandEvidence {
    attached: bool,
    writer: WriterEvidence,
    input: Option<DeliveryEvidence>,
}

/// An authenticated native client. Clones share one ordered command stream.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    endpoint: Endpoint,
    config: ClientConfig,
    owns_endpoint: bool,
    addr: EndpointAddr,
    state: Mutex<State>,
    lifecycle: watch::Sender<Lifecycle>,
    transport: watch::Sender<Option<Connection>>,
    transport_events: tokio::sync::broadcast::Sender<TransportEvent>,
    generation: AtomicU64,
    closed: CancellationToken,
    evidence: Arc<std::sync::Mutex<CommandEvidence>>,
    image_requests: tokio::sync::Semaphore,
    #[cfg(feature = "device")]
    image_cache: Mutex<(Option<crate::SessionId>, crate::images::Cache)>,
    #[cfg(feature = "blobs")]
    blobs: tokio::sync::Semaphore,
}

#[derive(Default)]
struct State {
    live: Option<Live>,
    attachment: Option<Request>,
    binding: Option<network::Binding>,
    routes: Vec<EndpointAddr>,
}
struct Live {
    connection: Connection,
    wire: Wire,
    protocol: crate::NegotiatedProtocol,
}

impl Client {
    /// Effective validated deadlines shared by all clones.
    pub fn config(&self) -> &ClientConfig {
        &self.inner.config
    }

    pub fn id(&self) -> EndpointId {
        self.inner.endpoint.id()
    }

    /// Changes whenever a transport is replaced or explicitly disconnected.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::SeqCst)
    }

    pub async fn negotiated_protocol(&self) -> Result<crate::NegotiatedProtocol> {
        let state = self.lock().await?;
        Ok(state
            .live
            .as_ref()
            .ok_or_else(disconnected)?
            .protocol
            .clone())
    }

    /// Check optional support without sending bytes or checking authorization.
    pub async fn preflight(&self, request: &Request) -> Result<()> {
        self.negotiated_protocol().await?.preflight(request)
    }

    pub fn lifecycle(&self) -> Lifecycle {
        *self.inner.lifecycle.borrow()
    }

    /// Subscribe before inspecting state to avoid missing a transition.
    pub fn subscribe_lifecycle(&self) -> watch::Receiver<Lifecycle> {
        self.inner.lifecycle.subscribe()
    }

    #[cfg(feature = "blobs")]
    pub(crate) fn blob_permit(&self) -> Result<tokio::sync::SemaphorePermit<'_>> {
        self.inner.blobs.try_acquire().map_err(|_| Error::Busy)
    }

    pub(crate) async fn connection(&self) -> Result<Connection> {
        let state = self.lock().await?;
        let live = state.live.as_ref().ok_or_else(disconnected)?;
        if live.connection.close_reason().is_some() {
            return Err(network::connection_error(&live.connection, disconnected()));
        }
        Ok(live.connection.clone())
    }

    async fn lock(&self) -> Result<tokio::sync::MutexGuard<'_, State>> {
        self.until_closed(async {
            tokio::time::timeout(self.inner.config.request_timeout, self.inner.state.lock())
                .await
                .map_err(|_| Error::Disconnected("command queue deadline exceeded".into()))
        })
        .await
    }

    async fn until_closed<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            _ = self.inner.closed.cancelled() => Err(Error::Disconnected("client is closed".into())),
            result = work => result,
        }
    }
}

#[cfg(all(test, feature = "device"))]
mod device_tests;

fn deadline<T>(
    work: impl Future<Output = Result<T>>,
    duration: Duration,
) -> impl Future<Output = Result<T>> {
    // Keep one copy of the child future instead of an async argument plus its timeout.
    tokio::time::timeout(duration, work).map(|result| {
        result.map_err(|_| Error::Disconnected("remote request deadline exceeded".into()))?
    })
}

fn disconnected() -> Error {
    Error::Disconnected("connection is not open".into())
}
