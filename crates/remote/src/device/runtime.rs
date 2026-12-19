use super::{
    Contact, Control, Grant, Identity,
    broker::Broker,
    discovery::{self, Discovery},
    now,
    registry::{self, Registry},
    rpc::{self, Enrollment},
};
use crate::{Access, EndpointAddr, EndpointId, Error, RelayUrl, Result, Server, SessionId};
use iroh::{Endpoint, endpoint::Connection};
use serde::Serialize;
use serde_json::json;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::{Mutex, Notify, RwLock};
use tokio_util::sync::CancellationToken;

pub(super) struct Runtime {
    pub server: Server,
    pub admission: super::AdmissionLimits,
    #[cfg(feature = "directory")]
    pub directory: Option<super::directory::Directory>,
    #[cfg(feature = "directory")]
    pub directory_watches: Arc<tokio::sync::Semaphore>,
    pub owner: EndpointId,
    pub endpoint: Endpoint,
    pub relay_urls: Vec<RelayUrl>,
    pub discovery: Discovery,
    #[cfg(feature = "tailnet")]
    pub tailnet: Option<super::tailnet::Tailnet>,
    pub broker: Broker,
    pub registry: Arc<Registry>,
    pub stop: CancellationToken,
    // Serialize durable updates and their live effects. Remote watches never hold this lock.
    pub updates: Mutex<()>,
    pub routes: RwLock<Routes>,
    pub changed: Notify,
    pub reports: tokio::sync::watch::Sender<()>,
}

struct Route<T> {
    value: T,
    end: CancellationToken,
}
impl<T> Route<T> {
    fn new(value: T) -> Self {
        Self {
            value,
            end: CancellationToken::new(),
        }
    }
}
struct HostRoute {
    contact: Contact,
    #[cfg(feature = "directory")]
    refresh: Mutex<()>,
}
impl HostRoute {
    fn route(contact: Contact) -> Route<Arc<Self>> {
        Route::new(Arc::new(Self {
            contact,
            #[cfg(feature = "directory")]
            refresh: Mutex::new(()),
        }))
    }
}

pub(super) struct Routes {
    apps: HashMap<EndpointId, Route<Grant>>,
    hosts: HashMap<EndpointId, Route<Arc<HostRoute>>>,
}
impl Routes {
    pub fn load(registry: &Registry, discovery: &Discovery) -> Self {
        let snapshot = registry.snapshot();
        let apps = snapshot
            .apps
            .into_iter()
            .filter(|(_, a)| a.grant.valid())
            .map(|(id, a)| (id, Route::new(a.grant)))
            .collect();
        let hosts = snapshot
            .hosts
            .into_iter()
            .map(|(id, h)| {
                discovery.remember(h.addr.clone());
                (id, HostRoute::route(h))
            })
            .collect();
        Self { apps, hosts }
    }
}
fn encode(value: impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(&value).map_err(|e| Error::Invalid(e.to_string()))
}

impl Runtime {
    pub(super) async fn images(
        &self,
        conn: &Connection,
        host: EndpointId,
        session: SessionId,
        plan: crate::images::Plan,
        wire: &mut crate::network::Wire,
    ) -> Result<()> {
        let peer = conn.remote_id();
        let routes = self.routes.read().await;
        let (grant, end) = if peer == self.owner {
            (
                Grant {
                    access: Access::ALL,
                    session: None,
                    expires: None,
                },
                self.stop.clone(),
            )
        } else {
            let app = routes
                .apps
                .get(&peer)
                .filter(|app| app.value.valid())
                .ok_or(Error::Denied)?;
            (app.value.clone(), app.end.clone())
        };
        let route = routes.hosts.get(&host).ok_or(Error::Denied)?;
        let (route, forgotten) = (route.value.clone(), route.end.clone());
        drop(routes);
        let known = plan.known.clone();
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err(Error::Denied),
            _ = end.cancelled() => Err(Error::Denied),
            _ = forgotten.cancelled() => Err(Error::Denied),
            _ = crate::server::wait_expiry(grant.expires) => Err(Error::Denied),
            result = async {
                let batch = self.broker.images(peer, &grant, &route.contact, session, plan).await?;
                if !grant.valid() || end.is_cancelled() || forgotten.is_cancelled() {
                    return Err(Error::Denied);
                }
                crate::server::reply(wire, Ok(crate::Response::Ok), true, true, std::time::Duration::from_secs(15)).await?;
                crate::images::send(wire, batch, known, &crate::images::Delivery::new(conn)).await
            } => result,
        }
    }

    pub fn address(&self) -> EndpointAddr {
        let mut addr = self.endpoint.addr();
        for relay in &self.relay_urls {
            addr = addr.with_relay_url(relay.clone());
        }
        addr
    }
    async fn store<T: Send + 'static>(
        &self,
        op: impl FnOnce(&Registry) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let registry = self.registry.clone();
        let result = tokio::task::spawn_blocking(move || op(&registry))
            .await
            .unwrap_or_else(|e| Err(Error::Uncertain(e.to_string())));
        if matches!(result, Err(Error::Uncertain(_))) {
            self.stop.cancel();
        }
        if result.is_ok() {
            self.reports.send_replace(());
        }
        result
    }
    fn apply(&self, id: EndpointId) {
        let grant = self.registry.terminal_grant(id).ok();
        self.server.set_grant(id, grant);
    }
    pub async fn admit(&self, conn: &Connection, request: Enrollment) -> Result<bool> {
        let peer = conn.remote_id();
        // Do not serialize owner revocation behind a remote policy lookup.
        #[cfg(feature = "tailnet")]
        let tailnet = if matches!(request, Enrollment::Tailnet) {
            Some(
                self.tailnet
                    .as_ref()
                    .ok_or(Error::Denied)?
                    .authorize(conn)
                    .await?,
            )
        } else {
            None
        };
        let _guard = self.updates.lock().await;
        let approved = match request {
            Enrollment::Ticket(ticket) => self.store(move |r| r.redeem(peer, &ticket)).await?,
            Enrollment::GuestTicket(ticket) => {
                self.store(move |r| r.redeem_guest(peer, &ticket)).await?
            }
            Enrollment::RequestGuestControl => {
                self.store(move |r| r.request_guest_control(peer)).await?;
                return Ok(true);
            }
            #[cfg(not(feature = "tailnet"))]
            Enrollment::Tailnet => return Err(Error::Denied),
            #[cfg(feature = "tailnet")]
            Enrollment::Tailnet => {
                // The registry checks provenance, revocation and expiry atomically.
                let grant = tailnet.ok_or(Error::Denied)?;
                let identity = Identity {
                    name: "Tailnet".into(),
                    grant,
                };
                self.store(move |r| r.import_tailnet(peer, identity))
                    .await?;
                true
            }
        };
        if approved {
            self.apply(peer);
        }
        Ok(approved)
    }
    async fn check_scope(&self, session: Option<SessionId>) -> Result<()> {
        if let Some(id) = session
            && !self.server.sessions().await?.contains(&id)
        {
            return Err(Error::Invalid("unknown local session".into()));
        }
        Ok(())
    }
    async fn contact(&self, id: EndpointId, value: Option<Contact>) -> Result<()> {
        if id == self.endpoint.id() || value.as_ref().is_some_and(|v| v.addr.id != id) {
            return Err(Error::Invalid("invalid host identity".into()));
        }
        let saved = value.clone();
        self.store(move |r| r.host(id, saved)).await?;
        let mut routes = self.routes.write().await;
        if let Some(old) = routes.hosts.remove(&id) {
            old.end.cancel();
            self.broker.forget(id).await;
            self.discovery.forget(id);
            #[cfg(feature = "directory")]
            if let Some(directory) = &self.directory {
                directory.forget(id).await?;
            }
        }
        if let Some(contact) = value {
            self.discovery.remember(contact.addr.clone());
            routes.hosts.insert(id, HostRoute::route(contact));
        }
        Ok(())
    }
    async fn set_app(&self, id: EndpointId, value: Option<Identity>) -> Result<()> {
        if id == self.owner || id == self.endpoint.id() {
            return Err(Error::Denied);
        }
        let grant = value.as_ref().map(|v| v.grant.clone());
        self.store(move |r| r.app(id, value)).await?;
        if grant.is_none() {
            self.server.revoke_publisher(id);
        }
        let mut routes = self.routes.write().await;
        if let Some(previous) = routes.apps.remove(&id) {
            previous.end.cancel();
            self.broker.revoke(id).await;
        }
        if let Some(grant) = grant {
            routes.apps.insert(id, Route::new(grant));
        }
        self.changed.notify_one();
        Ok(())
    }
    // Expiry releases idle writer leases too, even when no application sends another request.
    pub async fn expire_apps(&self) {
        loop {
            let changed = self.changed.notified();
            let deadline = {
                let mut routes = self.routes.write().await;
                let mut expired = Vec::new();
                routes.apps.retain(|id, route| {
                    if route.value.valid() {
                        return true;
                    }
                    route.end.cancel();
                    expired.push(*id);
                    false
                });
                for id in expired {
                    self.broker.revoke(id).await;
                }
                routes.apps.values().filter_map(|r| r.value.expires).min()
            };
            tokio::select! {
                _=self.stop.cancelled()=>return,
                _=changed=>{},
                _=crate::server::wait_expiry(deadline)=>{},
            }
        }
    }
    pub async fn execute(
        &self,
        peer: EndpointId,
        cmd: Control,
        session_images: bool,
    ) -> Result<Vec<u8>> {
        if let Control::DeviceReport | Control::WatchDeviceReport { .. } = &cmd {
            if peer != self.owner {
                return Err(Error::Denied);
            }
            let since = match cmd {
                Control::WatchDeviceReport { since } => Some(since),
                _ => None,
            };
            return encode(self.device_report(since).await?);
        }
        if matches!(cmd, Control::Hosts) || cmd.uses_data_capacity() {
            let routes = self.routes.read().await;
            let (grant, end) = if peer == self.owner {
                (
                    Grant {
                        access: Access::ALL,
                        session: None,
                        expires: None,
                    },
                    self.stop.clone(),
                )
            } else {
                let app = routes
                    .apps
                    .get(&peer)
                    .filter(|a| a.value.valid())
                    .ok_or(Error::Denied)?;
                (app.value.clone(), app.end.clone())
            };
            #[cfg(feature = "directory")]
            if let Control::Directory { host }
            | Control::WatchDirectory { host, .. }
            | Control::CachedDirectory { host } = cmd
            {
                let directory = self.directory.as_ref().ok_or(Error::Denied)?;
                let route = routes.hosts.get(&host).ok_or(Error::Denied)?;
                let (route, forgotten) = (route.value.clone(), route.end.clone());
                drop(routes);
                let cached = matches!(cmd, Control::CachedDirectory { .. });
                if cached && peer != self.owner {
                    return Err(Error::Denied);
                }
                let mut entry = tokio::select! {
                    biased;
                    _ = self.stop.cancelled() => return Err(Error::Denied),
                    _ = end.cancelled() => return Err(Error::Denied),
                    _ = forgotten.cancelled() => return Err(Error::Denied),
                    _ = crate::server::wait_expiry(grant.expires) => return Err(Error::Denied),
                    value = async {
                        // A waiting app must not block another app's refresh or an owner read.
                        if let Control::WatchDirectory { since, .. } = cmd {
                            let wait = super::directory::Wait::new(host, since, grant.session);
                            rpc::wait_directory(&self.endpoint, route.contact.addr.clone(), wait).await?;
                        }
                        let _guard = route.refresh.lock().await;
                        directory.read(&self.endpoint, route.contact.addr.clone(), cached, forgotten.clone()).await
                    } => value?,
                };
                if !grant.valid() || forgotten.is_cancelled() || end.is_cancelled() {
                    return Err(Error::Denied);
                }
                entry.restrict(&grant);
                return encode(entry);
            }
            let Control::Remote {
                host,
                session,
                request,
            } = cmd
            else {
                return encode(
                    routes
                        .hosts
                        .iter()
                        .map(|(id, h)| (id, &h.value.contact.name))
                        .collect::<HashMap<_, _>>(),
                );
            };
            let route = routes.hosts.get(&host).ok_or(Error::Denied)?;
            let (host_route, forgotten) = (route.value.clone(), route.end.clone());
            drop(routes);
            return tokio::select! {biased;
                _=end.cancelled()=>Err(Error::Denied),
                _=forgotten.cancelled()=>Err(Error::Denied),
                result=self.broker.call(peer,&grant,&host_route.contact,session,request)=>
                    encode(result?.with_image_support(session_images)),
            };
        }
        if peer != self.owner {
            return Err(Error::Denied);
        }
        match cmd {
            Control::Status => {
                let state = self.registry.snapshot();
                return encode(json!({
                    "id": self.endpoint.id(), "address": self.address(),
                    "apps": state.apps, "publishers": state.publishers,
                    "publications": self.server.publications(),
                    "devices": state.devices, "hosts": state.hosts, "pending": state.pending,
                    "guests": state.guests,
                    "admission": self.admission, "server": self.server.config(),
                    "active": self.server.active(), "diagnostics": discovery::diagnostics(&self.endpoint),
                    "outbound": self.broker.status().await,
                }));
            }
            Control::Discover => return encode(self.discovery.discovered()),
            Control::Sessions => return encode(self.server.sessions().await?),
            Control::Sharing { session } => {
                self.check_scope(Some(session)).await?;
                return encode(self.registry.sharing(session)?);
            }
            #[cfg(feature = "tailnet")]
            Control::Tailnet => {
                return encode(self.tailnet.as_ref().ok_or(Error::Denied)?.peers().await?);
            }
            #[cfg(not(feature = "tailnet"))]
            Control::Tailnet => {
                return Err(Error::Invalid(
                    "build the service with --features tailnet".into(),
                ));
            }
            Control::Disconnect { id } => return encode(self.server.disconnect(id)),
            Control::Redeem { ticket, name } => {
                let addr = registry::destination(&ticket)?;
                return self
                    .join(Contact { name, addr }, Enrollment::Ticket(ticket))
                    .await;
            }
            Control::RequestGuestControl { host } => {
                let addr = self
                    .routes
                    .read()
                    .await
                    .hosts
                    .get(&host)
                    .ok_or(Error::Denied)?
                    .value
                    .contact
                    .addr
                    .clone();
                return encode(
                    rpc::enroll(&self.endpoint, addr, Enrollment::RequestGuestControl).await?,
                );
            }
            Control::JoinTailnet { contact } => {
                return self.join(contact, Enrollment::Tailnet).await;
            }
            other => self.update(other).await,
        }
    }
    async fn join(&self, contact: Contact, request: Enrollment) -> Result<Vec<u8>> {
        if contact.addr.id == self.endpoint.id() {
            return Err(Error::Denied);
        }
        let id = contact.addr.id;
        let approved = rpc::enroll(&self.endpoint, contact.addr.clone(), request).await?;
        let _guard = self.updates.lock().await;
        self.contact(id, Some(contact)).await?;
        encode(json!({"host":id,"approved":approved}))
    }
    async fn update(&self, cmd: Control) -> Result<Vec<u8>> {
        let _guard = self.updates.lock().await;
        match cmd {
            Control::Invite {
                name,
                grant,
                ttl,
                automatic,
            } => {
                self.check_scope(grant.session).await?;
                let addr = self.address();
                return encode(
                    self.store(move |r| r.invite(addr, Identity { name, grant }, ttl, automatic))
                        .await?,
                );
            }
            Control::Share {
                name,
                session,
                write,
                ttl,
            } => {
                return self.share(name, session, write, false, ttl).await;
            }
            Control::ShareHistory {
                name,
                session,
                write,
                history,
                ttl,
            } => {
                return self.share(name, session, write, history, ttl).await;
            }
            Control::RevokeInvitation { ticket } => {
                self.store(move |r| r.revoke_invitation(&ticket)).await?;
            }
            Control::ApproveGuestControl { id, write } => {
                let changed = self.store(move |r| r.guest_control(id, write)).await?;
                // Remove old guest writers before enabling the approved guest.
                for peer in changed.iter().copied().filter(|peer| *peer != id) {
                    self.apply(peer);
                    self.server.release_peer(peer).await;
                }
                self.apply(id);
                self.server.release_peer(id).await;
            }
            Control::RevokeGuest { id } => {
                self.store(move |r| r.revoke_guest(id)).await?;
                self.apply(id);
                self.server.release_peer(id).await;
            }
            Control::Approve { id } => {
                self.store(move |r| r.approve(id)).await?;
                self.apply(id);
            }
            Control::Deny { id } => self.store(move |r| r.deny(id)).await?,
            Control::SetDevice { id, identity } => {
                self.check_scope(identity.grant.session).await?;
                self.store(move |r| r.device(id, Some(identity))).await?;
                self.apply(id);
            }
            Control::RevokeDevice { id } => {
                self.store(move |r| r.device(id, None)).await?;
                self.apply(id);
                self.server.release_peer(id).await;
            }
            Control::SetApp { id, identity } => self.set_app(id, Some(identity)).await?,
            Control::SetPublisher { id, identity } => {
                self.store(move |r| r.publisher(id, identity)).await?;
                self.server.revoke_publisher(id);
            }
            Control::RevokeApp { id } => self.set_app(id, None).await?,
            Control::Remember { id, contact } => self.contact(id, Some(contact)).await?,
            Control::Forget { id } => self.contact(id, None).await?,
            _ => return Err(Error::Denied),
        }
        encode(true)
    }
    async fn share(
        &self,
        name: String,
        session: SessionId,
        write: bool,
        history: bool,
        ttl: u64,
    ) -> Result<Vec<u8>> {
        self.check_scope(Some(session)).await?;
        let expires = now()
            .checked_add(ttl)
            .filter(|_| ttl != 0)
            .ok_or_else(|| Error::Invalid("share lifetime must be positive and finite".into()))?;
        let identity = Identity {
            name,
            grant: Grant {
                session: Some(session),
                expires: Some(expires),
                access: Access {
                    write,
                    history,
                    files: false,
                },
            },
        };
        let addr = self.address();
        encode(self.store(move |r| r.share(addr, identity, ttl)).await?)
    }
}
