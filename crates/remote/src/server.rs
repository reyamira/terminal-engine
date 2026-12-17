#[cfg(feature = "device")]
mod providers;
#[cfg(feature = "device")]
pub(crate) use providers::Provider;
#[cfg(feature = "device")]
pub(crate) const MAX_PROVIDER_STREAMS: usize = CLIENTS * (AUX_STREAMS + 2);

use crate::{
    Access, EndpointAddr, EndpointId, Error, Files, Host, Network, Request, Response, Result,
    SessionId, Uuid, network,
};
use futures_util::{StreamExt, stream::FuturesUnordered};
use iroh::endpoint::Connection;
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::watch,
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const CLIENTS: usize = 32;
const AUX_STREAMS: usize = 4;
// Limit incomplete handshakes and stalled sends, not an idle user's thinking time.
const HANDSHAKE: Duration = Duration::from_secs(10);
const REPLY: Duration = Duration::from_secs(30);

struct Service {
    host: Host,
    #[cfg(feature = "device")]
    providers: Mutex<HashMap<EndpointId, Arc<Provider>>>,
    #[cfg(feature = "directory")]
    published: watch::Sender<()>,
    files: Option<Files>,
    active: Mutex<HashMap<Uuid, Live>>,
    #[cfg(feature = "blobs")]
    blobs: tokio::sync::Semaphore,
    #[cfg(feature = "device")]
    pair: Option<tokio::sync::mpsc::Sender<Connection>>,
}

/// One authenticated terminal connection. `session` is its current attachment;
/// `scope` is the only session allowed by a limited grant.
#[derive(Clone, Debug, Serialize)]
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

/// A changed grant terminates old connections even if a peer is immediately re-added.
#[derive(Clone)]
struct Grant {
    access: Access,
    session: Option<SessionId>,
    expires: Option<u64>,
    end: CancellationToken,
}

impl Grant {
    fn unlimited(access: Access) -> Self {
        Self {
            access,
            session: None,
            expires: None,
            end: CancellationToken::new(),
        }
    }

    fn valid(&self) -> bool {
        !self.end.is_cancelled() && unexpired(self.expires)
    }

    fn authorize(&self, request: &Request) -> Result<()> {
        if !self.valid() {
            return Err(Error::Denied);
        }
        match request {
            Request::Attach { session } if self.session.is_some_and(|scope| scope != *session) => {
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

    async fn expired(&self) {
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

fn unexpired(expires: Option<u64>) -> bool {
    expires.is_none_or(|expires| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            < expires
    })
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
        let endpoint = network.bind().await?;
        Ok(Self::start(
            endpoint,
            Service {
                host,
                #[cfg(feature = "device")]
                providers: Mutex::default(),
                #[cfg(feature = "directory")]
                published: watch::channel(()).0,
                files,
                active: Mutex::new(HashMap::new()),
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
        Self::start(
            endpoint,
            Service {
                host,
                providers: Mutex::default(),
                #[cfg(feature = "directory")]
                published: watch::channel(()).0,
                files,
                active: Mutex::new(HashMap::new()),
                #[cfg(feature = "blobs")]
                blobs: tokio::sync::Semaphore::new(crate::blobs::TRANSFERS),
                pair: Some(pair),
            },
            peers
                .into_iter()
                .map(|(id, grant)| (id, grant.into()))
                .collect(),
        )
    }

    fn start(endpoint: iroh::Endpoint, service: Service, peers: Peers) -> Self {
        let stop = CancellationToken::new();
        let (grants, registry) = watch::channel(peers);
        let service = Arc::new(service);
        let task = tokio::spawn(serve(
            endpoint.clone(),
            service.clone(),
            registry,
            stop.clone(),
        ));
        Self {
            endpoint,
            service,
            grants,
            stop,
            task: Some(task),
        }
    }

    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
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

async fn serve(
    endpoint: iroh::Endpoint,
    service: Arc<Service>,
    peers: watch::Receiver<Peers>,
    stop: CancellationToken,
) {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _=stop.cancelled()=>break,
            Some(_)=clients.join_next(), if !clients.is_empty()=>{},
            incoming=endpoint.accept()=>{
                let Some(incoming)=incoming else {break};
                if clients.len()>=CLIENTS {incoming.refuse();continue;}
                let (service,peers,stop)=(service.clone(),peers.clone(),stop.clone());
                clients.spawn(async move {
                    let accept = async {
                        #[cfg(feature = "device")]
                        if service.pair.is_some() {
                            return network::accept_device(incoming).await;
                        }
                        network::accept(incoming).await
                    };
                    let conn=tokio::select!{
                        _=stop.cancelled()=>return,
                        ready=timeout(HANDSHAKE,accept)=>match ready {Ok(Ok(c))=>c,_=>return},
                    };
                    #[cfg(feature = "device")]
                    if conn.alpn() == crate::device::PAIR_ALPN {
                        if let Some(pair) = &service.pair {
                            if let Err(error) = pair.try_send(conn) {
                                error.into_inner().close(1u32.into(), b"pairing busy");
                            }
                        } else {
                            conn.close(1u32.into(), b"pairing disabled");
                        }
                        return;
                    }
                    let peer=conn.remote_id();
                    let Some(grant)=peers.borrow().get(&peer).filter(|grant| grant.valid()).cloned() else {
                        conn.close(1u32.into(),b"unpaired or expired");return;
                    };
                    let id = Uuid::new_v4();
                    let end = grant.end.child_token();
                    let Ok(binding) = network::binding(&conn) else {return};
                    let finished = CancellationToken::new();
                    let _finished = finished.clone().drop_guard();
                    service.active.lock().unwrap().insert(id, Live {
                        info: Active { id, peer, access: grant.access, session: None, scope: grant.session, expires: grant.expires },
                        binding, finished,
                        end: end.clone(),
                        #[cfg(feature = "device")]
                        link: None,
                    });
                    let _active = ActiveGuard { service: &service, id };
                    let session = ConnectionState {
                        id, peer, grant: &grant, service: &service,
                        #[cfg(feature = "blobs")]
                        attachment: tokio::sync::RwLock::new(()),
                        #[cfg(feature = "blobs")]
                        blob_bytes: std::sync::atomic::AtomicU64::new(0),
                    };
                    // Drop all dispatch futures before releasing leases and staged files.
                    tokio::select! {
                        biased;
                        _=stop.cancelled()=>{},
                        _=end.cancelled()=>{},
                        _=grant.expired()=>{},
                        _=conn.closed()=>{},
                        _=session.run(&conn)=>{},
                    }
                    end.cancel();
                    conn.close(0u32.into(),b"closed");
                    #[cfg(feature = "device")]
                    session.detach_provider().await;
                    service.host.disconnect(id).await;
                    if let Some(files)=&service.files {files.disconnect(id).await;}
                });
            }
        }
    }
    stop.cancel();
    while clients.join_next().await.is_some() {}
    endpoint.close().await;
}

struct ActiveGuard<'a> {
    service: &'a Service,
    id: Uuid,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.service.active.lock().unwrap().remove(&self.id);
    }
}

struct ConnectionState<'a> {
    id: Uuid,
    peer: EndpointId,
    grant: &'a Grant,
    service: &'a Service,
    #[cfg(feature = "blobs")]
    attachment: tokio::sync::RwLock<()>,
    #[cfg(feature = "blobs")]
    blob_bytes: std::sync::atomic::AtomicU64,
}

impl ConnectionState<'_> {
    async fn run(&self, conn: &Connection) -> Result<()> {
        let wire = timeout(HANDSHAKE, network::accept_stream(conn))
            .await
            .map_err(|_| Error::Busy)??;
        let commands = self.commands(wire);
        tokio::pin!(commands);
        let mut background = FuturesUnordered::new();
        loop {
            tokio::select! {
                result=&mut commands=>return result,
                Some(_)=background.next(), if !background.is_empty()=>{},
                stream=network::accept_stream(conn), if background.len()<AUX_STREAMS=>{
                    background.push(self.auxiliary(stream?));
                }
            }
        }
    }

    async fn host_call(&self, request: Request) -> Result<Response> {
        #[cfg(feature = "blobs")]
        let _attachment = if matches!(request, Request::Attach { .. }) {
            Some(self.attachment.write().await)
        } else {
            None
        };
        self.grant.authorize(&request)?;
        let request = if self.grant.session.is_some() && !self.grant.access.history {
            match request {
                Request::Sync { since } => Request::View { since },
                Request::Watch { since } => Request::ViewWatch { since },
                other => other,
            }
        } else {
            request
        };
        let mut response = if matches!(request, Request::List) {
            Response::Sessions(self.service.sessions(self.peer).await?)
        } else {
            #[cfg(feature = "device")]
            let result = self.route(request).await;
            #[cfg(not(feature = "device"))]
            let result = self
                .service
                .host
                .call(self.id, self.peer, self.grant.access, request)
                .await;
            result?
        };
        // Do not disclose a response that completed after its grant was revoked.
        if !self.grant.valid() {
            return Err(Error::Denied);
        }
        match &mut response {
            Response::Sessions(sessions) => {
                if let Some(scope) = self.grant.session {
                    sessions.retain(|session| *session == scope);
                }
            }
            Response::Attached(session) => {
                if let Some(live) = self.service.active.lock().unwrap().get_mut(&self.id) {
                    live.info.session = Some(*session);
                }
            }
            _ => {}
        }
        Ok(response)
    }

    // Only the authenticated peer that knows the old TLS binding may retire it.
    // Wait for owner cleanup before answering; no lease transfers to the new link.
    async fn opening(&self, wire: &mut network::Wire) -> Result<Request> {
        match network::receive::<network::Opening>(wire).await? {
            network::Opening::Command(request) => Ok(request),
            network::Opening::Replace { predecessor } => {
                let previous = self
                    .service
                    .active
                    .lock()
                    .unwrap()
                    .values()
                    .find(|live| {
                        live.info.peer == self.peer
                            && live.info.id != self.id
                            && live.binding == predecessor
                    })
                    .map(|live| (live.end.clone(), live.finished.clone()));
                if let Some((end, finished)) = previous {
                    end.cancel();
                    finished.cancelled().await;
                }
                Ok(Request::List)
            }
        }
    }

    async fn commands(&self, mut wire: network::Wire) -> Result<()> {
        let mut first = Some(
            timeout(HANDSHAKE, self.opening(&mut wire))
                .await
                .map_err(|_| Error::Busy)??,
        );
        loop {
            let request = match first.take() {
                Some(request) => request,
                None => network::receive::<Request>(&mut wire).await?,
            };
            let result = match self.grant.authorize(&request) {
                Err(error) => Err(error),
                Ok(()) => match request {
                    Request::Watch { .. }
                    | Request::ViewWatch { .. }
                    | Request::Upload { .. }
                    | Request::Download { .. } => {
                        Err(Error::Invalid("use a separate stream".into()))
                    }
                    _ => self.host_call(request).await,
                },
            };
            reply(&mut wire, result).await?;
        }
    }

    async fn auxiliary(&self, mut wire: network::Wire) -> Result<()> {
        #[cfg(feature = "blobs")]
        let request = {
            let opening = timeout(
                HANDSHAKE,
                network::receive::<crate::blobs::Opening>(&mut wire),
            )
            .await
            .map_err(|_| Error::Busy)??;
            match opening {
                crate::blobs::Opening::Command(request) => request,
                crate::blobs::Opening::Blobs { artifact_blobs } => {
                    return timeout(crate::blobs::DEADLINE, self.blobs(wire, artifact_blobs))
                        .await
                        .map_err(|_| Error::Busy)?;
                }
            }
        };
        #[cfg(not(feature = "blobs"))]
        let request = timeout(HANDSHAKE, network::receive::<Request>(&mut wire))
            .await
            .map_err(|_| Error::Busy)??;
        let result = match self.grant.authorize(&request) {
            Err(error) => Err(error),
            Ok(()) => match request {
                Request::Watch { .. } | Request::ViewWatch { .. } => tokio::select! {
                    _=network::receive::<Request>(&mut wire)=>return Ok(()),
                    response=self.host_call(request)=>response,
                },
                Request::Upload { .. } | Request::Download { .. } => match &self.service.files {
                    Some(files) => files.call(self.id, request).await,
                    None => Err(Error::Denied),
                },
                _ => Err(Error::Invalid("use the ordered command stream".into())),
            },
        };
        reply(&mut wire, result).await
    }

    #[cfg(feature = "blobs")]
    async fn blobs(&self, mut wire: network::Wire, transfer: crate::blobs::Transfer) -> Result<()> {
        // Freeze attachment identity, not the command stream or writer lease.
        // A concurrent Attach resumes when this bounded transfer ends.
        let _attachment = self.attachment.read().await;
        let prepare = || -> Result<_> {
            transfer.validate()?;
            self.grant.authorize(&Request::Artifact {
                id: transfer.id,
                offset: 0,
            })?;
            if !self.grant.access.history
                || self
                    .service
                    .active
                    .lock()
                    .unwrap()
                    .get(&self.id)
                    .and_then(|live| live.info.session)
                    != Some(transfer.session)
            {
                return Err(Error::Denied);
            }
            let permit = self.service.blobs.try_acquire().map_err(|_| Error::Busy)?;
            crate::blobs::reserve(&self.blob_bytes, transfer.bytes())?;
            Ok(permit)
        };
        let _permit = match prepare() {
            Ok(permit) => permit,
            Err(error) => return reply(&mut wire, Err(error)).await,
        };
        reply(&mut wire, Ok(Response::Ok)).await?;
        crate::blobs::send(
            &mut wire,
            &transfer,
            |offset| async move {
                match self
                    .host_call(Request::Artifact {
                        id: transfer.id,
                        offset,
                    })
                    .await?
                {
                    Response::Artifact(range) => Ok(range),
                    _ => Err(Error::Invalid("expected artifact range".into())),
                }
            },
            || self.grant.valid(),
            HANDSHAKE,
        )
        .await
    }
}

pub(crate) async fn reply(wire: &mut network::Wire, result: Result<Response>) -> Result<()> {
    let value = result.unwrap_or_else(|error| match error {
        Error::Uncertain(message) => Response::Uncertain(message),
        other => Response::Failure(other.to_string()),
    });
    timeout(REPLY, network::send(wire, &value))
        .await
        .map_err(|_| Error::Busy)?
}

#[cfg(all(test, feature = "device"))]
mod scopes;
