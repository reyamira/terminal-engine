mod authorization;
mod config;
mod connection;
mod streams;
pub use config::ServerConfig;

#[cfg(feature = "device")]
pub(crate) use authorization::wait_expiry;
use authorization::{Grant, unexpired};
use connection::serve;
#[cfg(any(feature = "device", test))]
pub(crate) use streams::reply;

#[cfg(feature = "device")]
mod providers;
#[cfg(feature = "device")]
pub(crate) use providers::Provider;

use crate::{
    Access, EndpointAddr, EndpointId, Error, Files, Host, Network, Request, Response, Result,
    SessionId, Uuid, network,
};
use iroh::{Watcher, endpoint::Connection};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, task::JoinHandle};
use tokio_util::sync::CancellationToken;

struct Service {
    host: Arc<Host>,
    config: ServerConfig,
    #[cfg(feature = "device")]
    providers: Mutex<HashMap<EndpointId, Arc<Provider>>>,
    #[cfg(feature = "directory")]
    published: watch::Sender<()>,
    files: Option<Files>,
    active: Mutex<HashMap<Uuid, Live>>,
    active_changed: watch::Sender<()>,
    #[cfg(feature = "blobs")]
    blobs: tokio::sync::Semaphore,
    #[cfg(feature = "device")]
    pair: Option<tokio::sync::mpsc::Sender<Connection>>,
}

/// One authenticated terminal connection. `session` is its current attachment;
/// `scope` is the only session allowed by a limited grant.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Active {
    pub id: Uuid,
    pub peer: EndpointId,
    pub access: Access,
    pub session: Option<SessionId>,
    pub scope: Option<SessionId>,
    pub expires: Option<u64>,
}

struct Live {
    info: Active,
    end: CancellationToken,
    binding: network::Binding,
    finished: CancellationToken,
    #[cfg(feature = "device")]
    link: Option<Arc<providers::Link>>,
}

type Peers = HashMap<EndpointId, Grant>;

/// An authenticated listener with a single host-owned set of sessions.
/// Dropping the server requests shutdown. Await `shutdown` for deterministic cleanup.
pub struct Server {
    endpoint: iroh::Endpoint,
    service: Arc<Service>,
    grants: watch::Sender<Peers>,
    stop: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl Server {
    pub async fn bind(
        network: Network,
        host: Host,
        peers: HashMap<EndpointId, Access>,
        files: Option<Files>,
    ) -> Result<Self> {
        Self::bind_with_config(network, host, peers, files, ServerConfig::default()).await
    }

    pub async fn bind_with_config(
        network: Network,
        host: Host,
        peers: HashMap<EndpointId, Access>,
        files: Option<Files>,
        config: ServerConfig,
    ) -> Result<Self> {
        config.validate()?;
        let endpoint = network.bind().await?;
        Ok(Self::start(
            endpoint,
            Service {
                config,
                host: Arc::new(host),
                #[cfg(feature = "device")]
                providers: Mutex::default(),
                #[cfg(feature = "directory")]
                published: watch::channel(()).0,
                files,
                active: Mutex::new(HashMap::new()),
                active_changed: watch::channel(()).0,
                #[cfg(feature = "blobs")]
                blobs: tokio::sync::Semaphore::new(crate::blobs::TRANSFERS),
                #[cfg(feature = "device")]
                pair: None,
            },
            peers
                .into_iter()
                .map(|(id, access)| (id, Grant::unlimited(access)))
                .collect(),
        ))
    }

    /// Serve terminal and pairing traffic on an already configured endpoint.
    /// Pairing receives the authenticated QUIC identity, never client-supplied authorization.
    #[cfg(feature = "device")]
    pub fn on_endpoint(
        endpoint: iroh::Endpoint,
        host: Host,
        peers: HashMap<EndpointId, crate::device::Grant>,
        files: Option<Files>,
        pair: tokio::sync::mpsc::Sender<Connection>,
    ) -> Self {
        Self::on_endpoint_with_config(endpoint, host, peers, files, pair, ServerConfig::default())
            .expect("default server policy is valid")
    }

    #[cfg(feature = "device")]
    pub fn on_endpoint_with_config(
        endpoint: iroh::Endpoint,
        host: Host,
        peers: HashMap<EndpointId, crate::device::Grant>,
        files: Option<Files>,
        pair: tokio::sync::mpsc::Sender<Connection>,
        config: ServerConfig,
    ) -> Result<Self> {
        config.validate()?;
        Ok(Self::start(
            endpoint,
            Service {
                config,
                host: Arc::new(host),
                providers: Mutex::default(),
                #[cfg(feature = "directory")]
                published: watch::channel(()).0,
                files,
                active: Mutex::new(HashMap::new()),
                active_changed: watch::channel(()).0,
                #[cfg(feature = "blobs")]
                blobs: tokio::sync::Semaphore::new(crate::blobs::TRANSFERS),
                pair: Some(pair),
            },
            peers
                .into_iter()
                .map(|(id, grant)| (id, grant.into()))
                .collect(),
        ))
    }

    /// Serve a shared host without owning the host or supplied endpoint lifetime.
    /// Shutdown releases this server's attachments, not concurrently published sessions.
    pub fn on_shared_endpoint(
        endpoint: iroh::Endpoint,
        host: Arc<Host>,
        peers: HashMap<EndpointId, Access>,
        files: Option<Files>,
    ) -> Result<Self> {
        Self::on_shared_endpoint_with_config(endpoint, host, peers, files, ServerConfig::default())
    }

    pub fn on_shared_endpoint_with_config(
        endpoint: iroh::Endpoint,
        host: Arc<Host>,
        peers: HashMap<EndpointId, Access>,
        files: Option<Files>,
        config: ServerConfig,
    ) -> Result<Self> {
        config.validate()?;
        if endpoint.is_closed() {
            return Err(Error::Disconnected("endpoint is closed".into()));
        }
        Ok(Self::start_with_ownership(
            endpoint,
            Service {
                config,
                host,
                #[cfg(feature = "device")]
                providers: Mutex::default(),
                #[cfg(feature = "directory")]
                published: watch::channel(()).0,
                files,
                active: Mutex::default(),
                active_changed: watch::channel(()).0,
                #[cfg(feature = "blobs")]
                blobs: tokio::sync::Semaphore::new(crate::blobs::TRANSFERS),
                #[cfg(feature = "device")]
                pair: None,
            },
            peers
                .into_iter()
                .map(|(id, access)| (id, Grant::unlimited(access)))
                .collect(),
            false,
        ))
    }

    fn start(endpoint: iroh::Endpoint, service: Service, peers: Peers) -> Self {
        Self::start_with_ownership(endpoint, service, peers, true)
    }

    fn start_with_ownership(
        endpoint: iroh::Endpoint,
        service: Service,
        peers: Peers,
        close_endpoint: bool,
    ) -> Self {
        let stop = CancellationToken::new();
        let (grants, registry) = watch::channel(peers);
        let service = Arc::new(service);
        let task = tokio::spawn(serve(
            endpoint.clone(),
            service.clone(),
            registry,
            stop.clone(),
            close_endpoint,
        ));
        Self {
            endpoint,
            service,
            grants,
            stop,
            task: Some(task),
        }
    }

    /// Effective validated listener policy, including unchanged defaults.
    pub fn config(&self) -> &ServerConfig {
        &self.service.config
    }

    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Forward a platform network event without replacing active connections.
    pub async fn network_change(&self) -> Result<()> {
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err(Error::Disconnected("server is closed".into())),
            result = network::network_change(&self.endpoint) => result,
        }
    }

    /// Call from a platform wake event, not a polling timer.
    pub async fn resume(&self) -> Result<()> {
        self.network_change().await
    }

    /// Consume network and wake notifications until shutdown or sender closure.
    /// Pending notifications coalesce because both request the same route refresh.
    /// A notification received during refresh remains pending for another pass.
    pub async fn follow_network_changes(
        &self,
        mut events: watch::Receiver<network::NetworkEvent>,
    ) -> Result<()> {
        loop {
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => return Ok(()),
                _ = self.endpoint.closed() => return Ok(()),
                changed = events.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    let _event = *events.borrow_and_update();
                    tokio::select! {
                        biased;
                        _ = self.stop.cancelled() => return Ok(()),
                        _ = self.endpoint.closed() => return Ok(()),
                        result = self.network_change() => result?,
                    }
                }
            }
        }
    }

    /// Explicitly withdraw a home relay with an observed connection failure.
    /// This owner-only action changes the endpoint's shared relay map.
    /// Serialize relay configuration changes in the embedding application.
    /// Iroh refreshes its network report and selects from the remaining relays.
    /// Connections may fail; this never replays commands or transfers writer leases.
    pub async fn withdraw_failed_relay(
        &self,
        relay: &iroh::RelayUrl,
    ) -> Result<Arc<iroh::RelayConfig>> {
        if self.endpoint.is_closed() {
            return Err(Error::Disconnected("endpoint is closed".into()));
        }
        let failed = self
            .endpoint
            .home_relay_status()
            .get()
            .iter()
            .any(|status| status.url() == relay && status.last_error().is_some());
        if !failed {
            return Err(Error::Invalid(
                "relay has no observed connection failure".into(),
            ));
        }
        self.endpoint
            .remove_relay(relay)
            .await
            .ok_or_else(|| Error::Invalid("relay is not configured".into()))
    }

    /// Restore a withdrawn relay only after an explicit owner decision.
    /// This replaces that URL's current configuration; never run it as a retry task.
    pub async fn restore_relay(
        &self,
        relay: iroh::RelayUrl,
        config: Arc<iroh::RelayConfig>,
    ) -> Result<()> {
        if self.endpoint.is_closed() {
            return Err(Error::Disconnected("endpoint is closed".into()));
        }
        self.endpoint.insert_relay(relay, config).await;
        Ok(())
    }

    #[cfg(feature = "device")]
    pub(crate) fn membership(&self) -> watch::Receiver<()> {
        self.service.host.membership()
    }

    #[cfg(feature = "directory")]
    pub(crate) fn grant_end(&self, peer: EndpointId) -> Result<CancellationToken> {
        self.grants
            .borrow()
            .get(&peer)
            .filter(|grant| grant.valid())
            .map(|grant| grant.end.clone())
            .ok_or(Error::Denied)
    }

    /// Replace or revoke this peer's local authorization. Already admitted writes
    /// are not undone by closing a connection.
    pub fn set_access(&self, peer: EndpointId, access: Option<Access>) {
        self.replace_grant(peer, access.map(Grant::unlimited));
    }

    #[cfg(feature = "device")]
    pub fn set_grant(&self, peer: EndpointId, grant: Option<crate::device::Grant>) {
        self.replace_grant(peer, grant.map(Grant::from));
    }

    fn replace_grant(&self, peer: EndpointId, grant: Option<Grant>) {
        self.grants.send_modify(|grants| {
            if let Some(old) = grants.remove(&peer) {
                old.end.cancel();
            }
            if let Some(grant) = grant {
                grants.insert(peer, grant);
            }
        });
    }

    /// Finish cleanup of a peer's revoked links before offering another writer lease.
    #[cfg(feature = "device")]
    pub(crate) async fn release_peer(&self, peer: EndpointId) {
        let finished: Vec<_> = self
            .service
            .active
            .lock()
            .unwrap()
            .values()
            .filter(|live| live.info.peer == peer && live.end.is_cancelled())
            .map(|live| live.finished.clone())
            .collect();
        for finished in finished {
            finished.cancelled().await;
        }
    }

    /// Subscribe before reading `active()`. Notifications require a fresh read.
    pub fn subscribe_active(&self) -> watch::Receiver<()> {
        self.service.active_changed.subscribe()
    }

    pub fn active(&self) -> Vec<Active> {
        self.service
            .active
            .lock()
            .unwrap()
            .values()
            .filter(|live| !live.end.is_cancelled() && unexpired(live.info.expires))
            .map(|live| live.info.clone())
            .collect()
    }

    pub fn disconnect(&self, id: Uuid) -> bool {
        let active = self.service.active.lock().unwrap();
        let Some(live) = active.get(&id) else {
            return false;
        };
        live.end.cancel();
        self.service.active_changed.send_replace(());
        true
    }

    /// List local sessions without borrowing a remote connection's grant or attachment.
    pub async fn sessions(&self) -> Result<Vec<SessionId>> {
        self.service.sessions(self.endpoint.id()).await
    }

    pub async fn shutdown(mut self) {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Service {
    async fn sessions(&self, peer: EndpointId) -> Result<Vec<SessionId>> {
        let sessions = self.host.sessions(peer).await?;
        #[cfg(feature = "device")]
        let sessions = self.include_providers(sessions);
        Ok(sessions)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

struct ConnectionState<'a> {
    id: Uuid,
    peer: EndpointId,
    grant: &'a Grant,
    service: &'a Service,
    engine_errors: std::sync::atomic::AtomicBool,
    remote_errors: std::sync::atomic::AtomicBool,
    image_requests: tokio::sync::Semaphore,
    auxiliary_requests: tokio::sync::Semaphore,
    image_enabled: std::sync::atomic::AtomicBool,
    attachment: tokio::sync::RwLock<()>,
    #[cfg(feature = "blobs")]
    blob_bytes: std::sync::atomic::AtomicU64,
}

#[cfg(all(test, feature = "device"))]
mod scopes;
