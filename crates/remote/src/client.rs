use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt;
use iroh::{
    Endpoint, EndpointAddr, EndpointId, TransportAddr, Watcher,
    endpoint::{Connection, PathEventStream},
};
use serde::Serialize;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Network, Request, Response, Result, SessionId,
    network::{self, Wire},
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DIAL_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_DELAYS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(100),
    Duration::from_millis(300),
];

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
    owns_endpoint: bool,
    addr: EndpointAddr,
    state: Mutex<State>,
    lifecycle: watch::Sender<Lifecycle>,
    generation: AtomicU64,
    closed: CancellationToken,
    evidence: Arc<std::sync::Mutex<CommandEvidence>>,
    #[cfg(feature = "blobs")]
    blobs: tokio::sync::Semaphore,
}

#[derive(Default)]
struct State {
    live: Option<Live>,
    attachment: Option<SessionId>,
    binding: Option<network::Binding>,
    routes: Vec<EndpointAddr>,
}
struct Live {
    connection: Connection,
    wire: Wire,
    protocol: crate::NegotiatedProtocol,
}

// An exchange can be cancelled after any byte was sent. Closing its connection
// prevents the next command from consuming the cancelled command's response.
struct Exchange {
    connection: Connection,
    armed: bool,
    evidence: Option<Arc<std::sync::Mutex<CommandEvidence>>>,
}
impl Exchange {
    fn new(connection: &Connection) -> Self {
        Self {
            connection: connection.clone(),
            armed: true,
            evidence: None,
        }
    }
    fn complete(&mut self) {
        self.armed = false;
    }
    fn command(
        connection: &Connection,
        evidence: &Arc<std::sync::Mutex<CommandEvidence>>,
        request: &Request,
    ) -> Self {
        if let Request::Input { id, .. } | Request::Key { id, .. } = request {
            evidence.lock().unwrap().input = Some(DeliveryEvidence {
                id: *id,
                state: DeliveryState::Pending,
            });
        }
        Self {
            connection: connection.clone(),
            armed: true,
            evidence: Some(evidence.clone()),
        }
    }
}
impl Drop for Exchange {
    fn drop(&mut self) {
        if self.armed {
            if let Some(evidence) = &self.evidence {
                let mut evidence = evidence.lock().unwrap();
                evidence.writer = WriterEvidence::Uncertain;
                if let Some(input) = &mut evidence.input {
                    if input.state == DeliveryState::Pending {
                        input.state = DeliveryState::Uncertain;
                    }
                }
            }
            self.connection
                .close(1u32.into(), b"cancelled or failed exchange");
        }
    }
}

impl Client {
    pub async fn connect(network: Network, addr: EndpointAddr) -> Result<Self> {
        Self::connect_candidates(network, vec![addr]).await
    }

    /// Try at most eight explicit routes for one authenticated peer.
    /// Relay candidates must describe registrations the peer actually maintains.
    /// Failed dials never send application commands or transfer writer authority.
    pub async fn connect_candidates(network: Network, routes: Vec<EndpointAddr>) -> Result<Self> {
        validate_routes(&routes)?;
        let endpoint = deadline(network.bind(), REQUEST_TIMEOUT).await?;
        Self::connect_inner(endpoint, routes, true).await
    }

    /// Use a device endpoint without taking ownership of its lifetime.
    /// Its registered private lookup may resolve an address containing only an ID.
    #[cfg(feature = "device")]
    pub async fn connect_on(endpoint: Endpoint, addr: EndpointAddr) -> Result<Self> {
        Self::connect_inner(endpoint, vec![addr], false).await
    }

    /// Try explicit alternatives on a shared device endpoint without owning it.
    #[cfg(feature = "device")]
    pub async fn connect_on_candidates(
        endpoint: Endpoint,
        routes: Vec<EndpointAddr>,
    ) -> Result<Self> {
        Self::connect_inner(endpoint, routes, false).await
    }

    async fn connect_inner(
        endpoint: Endpoint,
        routes: Vec<EndpointAddr>,
        owns_endpoint: bool,
    ) -> Result<Self> {
        validate_routes(&routes)?;
        let addr = routes[0].clone();
        let (lifecycle, _) = watch::channel(Lifecycle::Disconnected);
        let client = Self {
            inner: Arc::new(Inner {
                endpoint,
                owns_endpoint,
                addr,
                state: Mutex::new(State {
                    routes,
                    ..State::default()
                }),
                lifecycle,
                generation: AtomicU64::new(0),
                closed: CancellationToken::new(),
                evidence: Arc::new(std::sync::Mutex::new(CommandEvidence::default())),
                #[cfg(feature = "blobs")]
                blobs: tokio::sync::Semaphore::new(2),
            }),
        };
        client.reconnect().await?;
        Ok(client)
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

    /// Calls are never replayed unless they are read-only requests.
    /// A transport failure after a mutation starts returns `Error::Uncertain`.
    pub async fn call(&self, request: Request) -> Result<Response> {
        let safe = safe_read(&request);
        for attempt in 0..2 {
            let result = if independent(&request) {
                self.independent(&request).await
            } else {
                self.ordered(&request).await
            };
            match result {
                Err(error) if safe && transport_error(&error) && attempt == 0 => {
                    self.reconnect_inner(false).await?;
                }
                other => return other,
            }
        }
        unreachable!("the second attempt returns")
    }

    async fn ordered(&self, request: &Request) -> Result<Response> {
        let mut state = self.lock().await?;
        let session = if matches!(request, Request::Attach { .. }) {
            None
        } else {
            state.attachment
        };
        let expected = crate::validation::Expected::new(session, request)?;
        let live = state.live.as_mut().ok_or_else(disconnected)?;
        if live.connection.close_reason().is_some() {
            return Err(disconnected());
        }
        live.protocol.preflight(request)?;
        let mut exchange = Exchange::command(&live.connection, &self.inner.evidence, request);
        let result = self
            .until_closed(deadline(
                async {
                    network::send(&mut live.wire, request).await?;
                    network::receive::<Response>(&mut live.wire).await
                },
                REQUEST_TIMEOUT,
            ))
            .await;
        match result {
            Ok(response) => {
                if matches!(response, Response::Failure(_) | Response::Uncertain(_)) {
                    exchange.complete();
                    self.record_response(state.attachment, request, &response);
                    return response_result(response);
                }
                let response = expected
                    .validate(session, response)
                    .map_err(|error| invalid_response(request, error))?;
                exchange.complete();
                self.record_response(state.attachment, request, &response);
                if let Response::Attached(session) = &response {
                    state.attachment = Some(*session);
                }
                response_result(response)
            }
            Err(error) => Err(exchange_error(request, error)),
        }
    }

    async fn independent(&self, request: &Request) -> Result<Response> {
        let connection = self.connection().await?;
        self.preflight(request).await?;
        self.exchange_on(&connection, request).await
    }

    pub(crate) async fn file_call(
        &self,
        connection: &Connection,
        request: Request,
    ) -> Result<Response> {
        self.preflight(&request).await?;
        self.exchange_on(connection, &request).await
    }

    async fn exchange_on(&self, connection: &Connection, request: &Request) -> Result<Response> {
        let session = self.lock().await?.attachment;
        let expected = crate::validation::Expected::new(session, request)?;
        // Read-only streams are independent. Cancelling a watch must not
        // tear down the command stream or release its writer lease.
        let mut exchange =
            matches!(request, Request::Upload { .. }).then(|| Exchange::new(connection));
        let work = async {
            // Opening and sending a Watch still have deadlines; waiting for an
            // update does not. Idle readers must not generate reconnect traffic.
            let mut wire = deadline(
                async {
                    let mut wire = network::open(&connection).await?;
                    network::send(&mut wire, request).await?;
                    Ok(wire)
                },
                REQUEST_TIMEOUT,
            )
            .await?;
            if matches!(request, Request::Watch { .. } | Request::ViewWatch { .. }) {
                network::receive::<Response>(&mut wire).await
            } else {
                deadline(network::receive::<Response>(&mut wire), REQUEST_TIMEOUT).await
            }
        };
        match self.until_closed(work).await {
            Ok(response) => {
                if matches!(response, Response::Failure(_) | Response::Uncertain(_)) {
                    if let Some(guard) = &mut exchange {
                        guard.complete();
                    }
                    return response_result(response);
                }
                let response = expected
                    .validate(session, response)
                    .map_err(|error| invalid_response(request, error))?;
                if let Some(guard) = &mut exchange {
                    guard.complete();
                }
                Ok(response)
            }
            Err(error) => Err(exchange_error(request, error)),
        }
    }

    /// Replace the transport with bounded retry backoff and restore attachment.
    /// Writer authority and input are never restored or replayed.
    pub async fn reconnect(&self) -> Result<()> {
        self.reconnect_inner(true).await
    }

    /// Prioritize a new explicit route for this peer and replace the transport.
    /// This restores attachment only; it never reclaims a lease or replays input.
    pub async fn reconnect_via(&self, addr: EndpointAddr) -> Result<()> {
        if addr.id != self.inner.addr.id {
            return Err(Error::Invalid("route belongs to a different peer".into()));
        }
        {
            let mut state = self.lock().await?;
            state.routes.retain(|route| route != &addr);
            state.routes.insert(0, addr);
            state.routes.truncate(8);
        }
        self.reconnect().await
    }

    /// Call from the embedding platform's resume event, not a polling timer.
    /// Healthy QUIC connections retain their authority; lost links reattach read-only.
    pub async fn resume(&self) -> Result<()> {
        self.network_change().await?;
        self.reconnect_inner(false).await
    }

    async fn reconnect_inner(&self, force: bool) -> Result<()> {
        let mut state = self.lock().await?;
        if !force
            && state
                .live
                .as_ref()
                .is_some_and(|live| live.connection.close_reason().is_none())
        {
            return Ok(());
        }
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        self.inner.evidence.lock().unwrap().writer = WriterEvidence::Unclaimed;
        if let Some(live) = state.live.take() {
            live.connection.close(0u32.into(), b"reconnecting");
        }
        self.inner.lifecycle.send_replace(Lifecycle::Reconnecting);
        let mut transition = Reconnecting {
            inner: &self.inner,
            complete: false,
        };
        let mut error = disconnected();
        for delay in RETRY_DELAYS {
            if !delay.is_zero() {
                self.until_closed(async {
                    tokio::time::sleep(delay).await;
                    Ok(())
                })
                .await?;
            }
            for addr in &state.routes {
                match self
                    .until_closed(deadline(
                        self.establish(addr.clone(), state.attachment, state.binding),
                        DIAL_TIMEOUT,
                    ))
                    .await
                {
                    Ok(live) => {
                        let connection = live.connection.clone();
                        state.binding = Some(network::binding(&connection)?);
                        state.live = Some(live);
                        self.inner.lifecycle.send_replace(Lifecycle::Connected);
                        transition.complete = true;
                        self.monitor(connection);
                        return Ok(());
                    }
                    Err(failure) => {
                        if !transport_error(&failure) {
                            return Err(failure);
                        }
                        error = failure;
                    }
                }
            }
        }
        Err(error)
    }

    async fn establish(
        &self,
        addr: EndpointAddr,
        attachment: Option<SessionId>,
        previous: Option<network::Binding>,
    ) -> Result<Live> {
        #[cfg(feature = "device")]
        let connection = if self.inner.owns_endpoint {
            network::dial(&self.inner.endpoint, addr).await?
        } else {
            network::dial_device(&self.inner.endpoint, addr).await?
        };
        #[cfg(not(feature = "device"))]
        let connection = network::dial(&self.inner.endpoint, addr).await?;
        let mut exchange = Exchange::new(&connection);
        let mut wire = network::open(&connection).await?;
        let protocol = if connection.alpn() == network::NEGOTIATION_ALPN {
            network::send(
                &mut wire,
                &network::Opening::Negotiate {
                    negotiate: crate::protocol::Negotiation::current(),
                },
            )
            .await?;
            match network::receive::<crate::protocol::NegotiationReply>(&mut wire).await? {
                crate::protocol::NegotiationReply::Supported(protocol)
                    if protocol.version == crate::PROTOCOL_VERSION && !protocol.legacy =>
                {
                    protocol
                }
                _ => {
                    return Err(Error::Invalid(
                        "incompatible remote protocol; upgrade the older peer".into(),
                    ));
                }
            }
        } else {
            crate::NegotiatedProtocol::legacy()
        };
        // Establish the ordered command stream before any independent stream.
        if let (Some(_), Some(predecessor)) = (attachment, previous)
            && protocol.capabilities.supports("connection_replacement")
        {
            network::send(&mut wire, &network::Opening::Replace { predecessor }).await?;
        } else {
            network::send(&mut wire, &Request::List).await?;
        }
        match response_result(network::receive(&mut wire).await?)? {
            Response::Sessions(_) => {}
            _ => return Err(Error::Invalid("unexpected initialization response".into())),
        }
        if let Some(session) = attachment {
            network::send(&mut wire, &Request::Attach { session }).await?;
            match response_result(network::receive(&mut wire).await?)? {
                Response::Attached(attached) if attached == session => {}
                _ => return Err(Error::Invalid("unexpected attachment response".into())),
            }
        }
        exchange.complete();
        self.inner.evidence.lock().unwrap().attached = attachment.is_some();
        Ok(Live {
            connection,
            wire,
            protocol,
        })
    }

    fn monitor(&self, connection: Connection) {
        let inner = Arc::downgrade(&self.inner);
        let generation = self.inner.generation.load(Ordering::SeqCst);
        let closed = self.inner.closed.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = closed.cancelled() => return,
                _ = connection.closed() => {}
            }
            if let Some(inner) = inner.upgrade() {
                // Locking serializes this notification with reconnect publication.
                let _state = inner.state.lock().await;
                if inner.generation.load(Ordering::SeqCst) == generation
                    && !inner.closed.is_cancelled()
                {
                    let mut evidence = inner.evidence.lock().unwrap();
                    if evidence.writer == WriterEvidence::Claimed {
                        evidence.writer = WriterEvidence::Uncertain;
                    }
                    inner.lifecycle.send_replace(Lifecycle::Disconnected);
                }
            }
        });
    }

    /// Close the current transport without discarding the local endpoint identity.
    pub async fn disconnect(&self) {
        let mut state = self.inner.state.lock().await;
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        self.inner.evidence.lock().unwrap().writer = WriterEvidence::Unclaimed;
        if let Some(live) = state.live.take() {
            live.connection.close(0u32.into(), b"disconnected");
        }
        if !self.inner.closed.is_cancelled() {
            self.inner.lifecycle.send_replace(Lifecycle::Disconnected);
        }
    }

    /// Permanently close this client and interrupt all outstanding calls.
    pub async fn close(&self) {
        self.inner.closed.cancel();
        self.inner.lifecycle.send_replace(Lifecycle::Closed);
        if self.inner.owns_endpoint {
            // Closing an owned endpoint also interrupts a command holding the mutex.
            self.inner.endpoint.close().await;
        }
        let mut state = self.inner.state.lock().await;
        self.inner.evidence.lock().unwrap().writer = WriterEvidence::Unclaimed;
        if let Some(live) = state.live.take() {
            live.connection.close(0u32.into(), b"client closed");
        }
        self.inner.lifecycle.send_replace(Lifecycle::Closed);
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
                    "capabilities": (["physical_key", "artifacts", "visible_view", "connection_replacement", "files", "artifact_blobs", "semantic_snapshot"]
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

    fn record_response(
        &self,
        attachment: Option<SessionId>,
        request: &Request,
        response: &Response,
    ) {
        let mut evidence = self.inner.evidence.lock().unwrap();
        match response {
            Response::Attached(session) => {
                evidence.attached = true;
                if attachment != Some(*session) {
                    evidence.writer = WriterEvidence::Unclaimed;
                }
            }
            Response::Ok if matches!(request, Request::Claim) => {
                evidence.writer = WriterEvidence::Claimed
            }
            Response::Ok if matches!(request, Request::Release) => {
                evidence.writer = WriterEvidence::Unclaimed
            }
            Response::Uncertain(_) => evidence.writer = WriterEvidence::Uncertain,
            _ => {}
        }
        if matches!(request, Request::Input { .. } | Request::Key { .. }) {
            if let Some(input) = &mut evidence.input {
                input.state = match response {
                    Response::Input(crate::InputStatus::Accepted { .. }) => DeliveryState::Accepted,
                    Response::Failure(_) => DeliveryState::Rejected,
                    _ => DeliveryState::Uncertain,
                };
            }
        }
        if let Request::Receipt { id } = request
            && let Response::Input(crate::InputStatus::Accepted { .. }) = response
            && let Some(input) = &mut evidence.input
            && input.id == *id
        {
            input.state = DeliveryState::Accepted;
        }
    }

    /// Notify Iroh when the embedding platform detects a network change.
    pub async fn network_change(&self) -> Result<()> {
        self.until_closed(async {
            self.inner.endpoint.network_change().await;
            Ok(())
        })
        .await
    }

    #[cfg(feature = "blobs")]
    pub(crate) fn blob_permit(&self) -> Result<tokio::sync::SemaphorePermit<'_>> {
        self.inner.blobs.try_acquire().map_err(|_| Error::Busy)
    }

    pub(crate) async fn connection(&self) -> Result<Connection> {
        let state = self.lock().await?;
        let live = state.live.as_ref().ok_or_else(disconnected)?;
        if live.connection.close_reason().is_some() {
            return Err(disconnected());
        }
        Ok(live.connection.clone())
    }

    async fn lock(&self) -> Result<tokio::sync::MutexGuard<'_, State>> {
        self.until_closed(async {
            tokio::time::timeout(REQUEST_TIMEOUT, self.inner.state.lock())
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

impl Drop for Inner {
    fn drop(&mut self) {
        self.closed.cancel();
        if let Some(live) = self.state.get_mut().live.take() {
            live.connection.close(0u32.into(), b"client dropped");
        }
    }
}

struct Reconnecting<'a> {
    inner: &'a Inner,
    complete: bool,
}
impl Drop for Reconnecting<'_> {
    fn drop(&mut self) {
        if !self.complete && !self.inner.closed.is_cancelled() {
            self.inner.lifecycle.send_replace(Lifecycle::Disconnected);
        }
    }
}

async fn deadline<T>(work: impl Future<Output = Result<T>>, duration: Duration) -> Result<T> {
    tokio::time::timeout(duration, work)
        .await
        .map_err(|_| Error::Disconnected("remote request deadline exceeded".into()))?
}

fn validate_routes(routes: &[EndpointAddr]) -> Result<()> {
    if routes.is_empty() || routes.len() > 8 {
        return Err(Error::Invalid(
            "provide between one and eight peer routes".into(),
        ));
    }
    if routes.iter().any(|route| route.id != routes[0].id) {
        return Err(Error::Invalid("all routes must belong to one peer".into()));
    }
    Ok(())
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
fn disconnected() -> Error {
    Error::Disconnected("connection is not open".into())
}
fn independent(request: &Request) -> bool {
    matches!(
        request,
        Request::Watch { .. }
            | Request::ViewWatch { .. }
            | Request::Download { .. }
            | Request::Upload { .. }
    )
}
fn safe_read(request: &Request) -> bool {
    matches!(
        request,
        Request::List
            | Request::Sync { .. }
            | Request::Watch { .. }
            | Request::View { .. }
            | Request::ViewWatch { .. }
            | Request::Receipt { .. }
            | Request::History { .. }
            | Request::Semantic
            | Request::Checkpoint
            | Request::Download { .. }
            | Request::Artifact { .. }
    )
}
fn transport_error(error: &Error) -> bool {
    matches!(error, Error::Disconnected(_) | Error::Io(_))
}
fn exchange_error(request: &Request, error: Error) -> Error {
    if !safe_read(request) && transport_error(&error) {
        Error::Uncertain(error.to_string())
    } else {
        error
    }
}
fn response_result(response: Response) -> Result<Response> {
    match response {
        Response::Failure(message) => Err(Error::Remote(message)),
        Response::Uncertain(message) => Err(Error::Uncertain(message)),
        other => Ok(other),
    }
}

#[cfg(all(test, feature = "device"))]
mod device_tests {
    use super::*;
    use crate::{SecretKey, device::discovery::Discovery};

    #[tokio::test]
    async fn private_lookup_and_client_close_preserve_shared_endpoint() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
            server.set_alpns(vec![crate::TERMINAL_ALPN.to_vec()]);
            let discovery = Discovery::default();
            discovery.remember(server.addr());
            let endpoint = Network::direct(SecretKey::generate())
                .bind_device(&discovery)
                .await
                .unwrap();
            let server_task = tokio::spawn({
                let server = server.clone();
                async move {
                    for _ in 0..2 {
                        let connection = network::accept(server.accept().await.unwrap())
                            .await
                            .unwrap();
                        let mut wire = network::accept_stream(&connection).await.unwrap();
                        assert!(matches!(
                            network::receive::<Request>(&mut wire).await.unwrap(),
                            Request::List
                        ));
                        network::send(&mut wire, &Response::Sessions(Vec::new()))
                            .await
                            .unwrap();
                        connection.closed().await;
                    }
                }
            });
            let addr = EndpointAddr::from(server.id());
            let first = Client::connect_on(endpoint.clone(), addr.clone())
                .await
                .unwrap();
            first.close().await;
            assert!(!endpoint.is_closed());
            let second = Client::connect_on(endpoint.clone(), addr).await.unwrap();
            second.close().await;
            server_task.await.unwrap();
            tokio::join!(endpoint.close(), server.close());
        })
        .await
        .expect("private shared endpoint deadline");
    }
}

fn invalid_response(request: &Request, error: Error) -> Error {
    if safe_read(request) {
        error
    } else {
        Error::Uncertain(error.to_string())
    }
}
