//! Endpoint ownership, connection setup, and transport recovery.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use iroh::{Endpoint, EndpointAddr, endpoint::Connection};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use super::commands::{Exchange, response_result, transport_error};
use super::{
    Client, ClientConfig, CommandEvidence, Inner, Lifecycle, Live, State, WriterEvidence, deadline,
    disconnected,
};
use crate::{Error, Network, Request, Response, Result, network};

const RETRY_DELAYS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(100),
    Duration::from_millis(300),
];

impl Client {
    pub async fn connect(network: Network, addr: EndpointAddr) -> Result<Self> {
        Self::connect_candidates(network, vec![addr]).await
    }

    pub async fn connect_with_config(
        network: Network,
        addr: EndpointAddr,
        config: ClientConfig,
    ) -> Result<Self> {
        Self::connect_candidates_with_config(network, vec![addr], config).await
    }

    /// Try at most eight explicit routes for one authenticated peer.
    /// Relay candidates must describe registrations the peer actually maintains.
    /// Failed dials never send application commands or transfer writer authority.
    pub async fn connect_candidates(network: Network, routes: Vec<EndpointAddr>) -> Result<Self> {
        Self::connect_candidates_with_config(network, routes, ClientConfig::default()).await
    }

    pub async fn connect_candidates_with_config(
        network: Network,
        routes: Vec<EndpointAddr>,
        config: ClientConfig,
    ) -> Result<Self> {
        config.validate()?;
        validate_routes(&routes)?;
        let endpoint = deadline(network.bind(), config.request_timeout).await?;
        Self::connect_inner(endpoint, routes, true, config).await
    }

    /// Use a configured endpoint without taking ownership of its lifetime.
    /// The owner must close it after all shared clients and servers stop.
    /// Registered private lookup may resolve an address containing only an ID.
    pub async fn connect_on(endpoint: Endpoint, addr: EndpointAddr) -> Result<Self> {
        Self::connect_on_with_config(endpoint, addr, ClientConfig::default()).await
    }

    pub async fn connect_on_with_config(
        endpoint: Endpoint,
        addr: EndpointAddr,
        config: ClientConfig,
    ) -> Result<Self> {
        Self::connect_inner(endpoint, vec![addr], false, config).await
    }

    /// Try explicit alternatives on a shared device endpoint without owning it.
    #[cfg(feature = "device")]
    pub async fn connect_on_candidates(
        endpoint: Endpoint,
        routes: Vec<EndpointAddr>,
    ) -> Result<Self> {
        Self::connect_on_candidates_with_config(endpoint, routes, ClientConfig::default()).await
    }

    #[cfg(feature = "device")]
    pub async fn connect_on_candidates_with_config(
        endpoint: Endpoint,
        routes: Vec<EndpointAddr>,
        config: ClientConfig,
    ) -> Result<Self> {
        Self::connect_inner(endpoint, routes, false, config).await
    }

    async fn connect_inner(
        endpoint: Endpoint,
        routes: Vec<EndpointAddr>,
        owns_endpoint: bool,
        config: ClientConfig,
    ) -> Result<Self> {
        config.validate()?;
        validate_routes(&routes)?;
        let addr = routes[0].clone();
        let (lifecycle, _) = watch::channel(Lifecycle::Disconnected);
        let client = Self {
            inner: Arc::new(Inner {
                endpoint,
                config,
                owns_endpoint,
                addr,
                state: Mutex::new(State {
                    routes,
                    ..State::default()
                }),
                lifecycle,
                transport: watch::channel(None).0,
                transport_events: tokio::sync::broadcast::channel(64).0,
                generation: AtomicU64::new(0),
                closed: CancellationToken::new(),
                evidence: Arc::new(std::sync::Mutex::new(CommandEvidence::default())),
                image_requests: tokio::sync::Semaphore::new(2),
                #[cfg(feature = "device")]
                image_cache: Mutex::new((None, crate::images::Cache::default())),
                #[cfg(feature = "blobs")]
                blobs: tokio::sync::Semaphore::new(2),
            }),
        };
        client.reconnect().await?;
        Ok(client)
    }

    /// Replace the transport with bounded retry backoff and restore attachment.
    /// Dial attempts share the configured replacement budget after command admission.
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

    pub(super) async fn reconnect_inner(&self, force: bool) -> Result<()> {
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
        self.inner.transport.send_replace(None);
        self.inner.publish_lifecycle(Lifecycle::Reconnecting);
        let mut transition = Reconnecting {
            inner: &self.inner,
            complete: false,
        };
        let reconnect = async {
            let mut error = disconnected();
            for delay in RETRY_DELAYS {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                for addr in &state.routes {
                    match deadline(
                        self.establish(addr.clone(), state.attachment.as_ref(), state.binding),
                        self.inner.config.dial_timeout,
                    )
                    .await
                    {
                        Ok(live) => {
                            let connection = live.connection.clone();
                            state.binding = Some(network::binding(&connection)?);
                            state.live = Some(live);
                            self.inner.transport.send_replace(Some(connection.clone()));
                            self.inner.publish_lifecycle(Lifecycle::Connected);
                            transition.complete = true;
                            self.monitor_paths(connection.clone());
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
        };
        self.until_closed(deadline(reconnect, self.inner.config.reconnect_timeout))
            .await
    }

    async fn establish(
        &self,
        addr: EndpointAddr,
        attachment: Option<&Request>,
        previous: Option<network::Binding>,
    ) -> Result<Live> {
        #[cfg(feature = "device")]
        let connection = if self.inner.owns_endpoint {
            network::dial_with_timeout(&self.inner.endpoint, addr, self.inner.config.dial_timeout)
                .await?
        } else {
            network::dial_device_with_timeout(
                &self.inner.endpoint,
                addr,
                self.inner.config.dial_timeout,
            )
            .await?
        };
        #[cfg(not(feature = "device"))]
        let connection =
            network::dial_with_timeout(&self.inner.endpoint, addr, self.inner.config.dial_timeout)
                .await?;
        // Keep the guard alive through error classification. Its local close
        // replaces the peer's authenticated QUIC close reason in Noq.
        let mut exchange = Exchange::new(&connection);
        let setup = async {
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
            if let Some(predecessor) = previous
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
            if let Some(attachment) = attachment {
                protocol.preflight(attachment)?;
                network::send(&mut wire, attachment).await?;
                match response_result(network::receive(&mut wire).await?)? {
                    Response::Attached(attached) if Some(attached) == attachment.attachment() => {}
                    _ => return Err(Error::Invalid("unexpected attachment response".into())),
                }
            }
            Ok((wire, protocol))
        }
        .await;
        let (wire, protocol) =
            setup.map_err(|error| network::connection_error(&connection, error))?;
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
                    inner.transport.send_replace(None);
                    inner.publish_lifecycle(Lifecycle::Disconnected);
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
        self.inner.transport.send_replace(None);
        if !self.inner.closed.is_cancelled() {
            self.inner.publish_lifecycle(Lifecycle::Disconnected);
        }
    }

    /// Permanently close this client and interrupt all outstanding calls.
    pub async fn close(&self) {
        self.inner.closed.cancel();
        self.inner.transport.send_replace(None);
        self.inner.publish_lifecycle(Lifecycle::Closed);
        if self.inner.owns_endpoint {
            // Closing an owned endpoint also interrupts a command holding the mutex.
            self.inner.endpoint.close().await;
        }
        let mut state = self.inner.state.lock().await;
        self.inner.evidence.lock().unwrap().writer = WriterEvidence::Unclaimed;
        if let Some(live) = state.live.take() {
            live.connection.close(0u32.into(), b"client closed");
        }
    }

    /// Notify Iroh when the embedding platform detects a network change.
    /// This refreshes routes without replacing a healthy connection.
    pub async fn network_change(&self) -> Result<()> {
        self.until_closed(network::network_change(&self.inner.endpoint))
            .await
    }

    /// Consume platform notifications until this client closes or senders drop.
    /// Notifications may coalesce: both variants request the same current-state
    /// repair. Events received during repair remain pending for the next pass.
    /// Closed transports reattach read-only; healthy transports keep authority.
    pub async fn follow_network_changes(
        &self,
        mut events: watch::Receiver<network::NetworkEvent>,
    ) -> Result<()> {
        loop {
            tokio::select! {
                biased;
                _ = self.inner.closed.cancelled() => return Ok(()),
                changed = events.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    let _event = *events.borrow_and_update();
                    tokio::select! {
                        biased;
                        _ = self.inner.closed.cancelled() => return Ok(()),
                        result = self.resume() => result?,
                    }
                }
            }
        }
    }

    /// Ask Iroh to refresh routes, then await a selected direct path.
    /// The deadline includes refresh time. Timeout and cancellation leave the
    /// existing connection, attachment, and writer authority untouched.
    /// This does not dial, retry commands, or delay Iroh's path selection.
    pub async fn restore_direct(&self, timeout: Duration) -> Result<network::DirectRestoration> {
        let connection = self
            .inner
            .transport
            .borrow()
            .clone()
            .ok_or_else(disconnected)?;
        self.until_closed(network::restore_direct(
            &self.inner.endpoint,
            &connection,
            timeout,
        ))
        .await
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.closed.cancel();
        self.transport.send_replace(None);
        self.publish_lifecycle(Lifecycle::Closed);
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
            self.inner.publish_lifecycle(Lifecycle::Disconnected);
        }
    }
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
