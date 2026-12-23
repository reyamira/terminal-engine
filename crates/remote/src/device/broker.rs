//! Isolated, fixed-session app connections on one device endpoint.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

use tokio::{
    sync::{Mutex, OnceCell, OwnedMutexGuard, oneshot, watch},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

use crate::{Client, EndpointId, Error, Lifecycle, Request, Response, Result, SessionId, Uuid};

use super::{Contact, Grant, now};

#[cfg(test)]
mod tests;

type Key = (EndpointId, Option<SessionId>, EndpointId);

// Leave room below the server's 32-client cap while old transports close.
const HOST_SLOTS: usize = 16;

/// App identities and grants must come from the authenticated local control service.
pub struct Broker {
    endpoint: iroh::Endpoint,
    client_config: crate::ClientConfig,
    state: Arc<StdMutex<State>>,
    admission: Arc<Mutex<()>>,
    stop: CancellationToken,
    input_key: [u8; 32],
    tasks: StdMutex<JoinSet<()>>,
}

#[derive(Default)]
struct State {
    slots: HashMap<Key, Arc<Slot>>,
    apps: HashMap<EndpointId, CancellationToken>,
    tick: u64,
}

impl State {
    fn has_room(&self, key: Key) -> bool {
        self.slots.contains_key(&key)
            || self.slots.keys().filter(|(id, _, _)| *id == key.0).count() < HOST_SLOTS
    }
}

struct Slot {
    client: OnceCell<Client>,
    ordered: Arc<Mutex<Ownership>>,
    end: CancellationToken,
    users: AtomicUsize,
    last_used: AtomicU64,
    collaboration: AtomicBool,
}

#[derive(Default)]
struct Ownership {
    writer: Option<Writer>,
    lifecycle: Option<watch::Receiver<Lifecycle>>,
    uploads: HashSet<String>,
}

struct Writer {
    expires: Option<u64>,
}

enum Reply {
    Terminal(Response),
    Images(crate::images::Batch),
}

impl Broker {
    #[cfg(test)]
    pub fn new(endpoint: iroh::Endpoint) -> Self {
        Self::with_config(endpoint, crate::ClientConfig::default())
    }

    pub(super) fn with_config(
        endpoint: iroh::Endpoint,
        client_config: crate::ClientConfig,
    ) -> Self {
        let input_key = blake3::derive_key(
            "terminal-engine device broker input v1",
            &endpoint.secret_key().to_bytes(),
        );
        Self {
            endpoint,
            client_config,
            state: Arc::new(StdMutex::new(State::default())),
            admission: Arc::new(Mutex::new(())),
            stop: CancellationToken::new(),
            input_key,
            tasks: StdMutex::new(JoinSet::new()),
        }
    }

    pub async fn call(
        &self,
        app: EndpointId,
        grant: &Grant,
        host: &Contact,
        session: Option<SessionId>,
        request: Request,
    ) -> Result<Response> {
        match self
            .exchange(app, grant, host, session, request, None)
            .await?
        {
            Reply::Terminal(response) => Ok(response),
            Reply::Images(_) => unreachable!("terminal exchange returns terminal response"),
        }
    }

    pub(super) async fn images(
        &self,
        app: EndpointId,
        grant: &Grant,
        host: &Contact,
        session: SessionId,
        plan: crate::images::Plan,
    ) -> Result<crate::images::Batch> {
        plan.validate()?;
        if grant.session.is_some() && !grant.access.history {
            return Err(Error::Denied);
        }
        if plan.since.session != session || plan.next.session != session {
            return Err(Error::Invalid(
                "image cursor belongs to another session".into(),
            ));
        }
        let request = Request::Sync {
            since: Some(plan.since),
        };
        match self
            .exchange(app, grant, host, Some(session), request, Some(plan))
            .await?
        {
            Reply::Images(batch) => Ok(batch),
            Reply::Terminal(_) => unreachable!("image exchange returns image batch"),
        }
    }

    async fn exchange(
        &self,
        app: EndpointId,
        grant: &Grant,
        host: &Contact,
        session: Option<SessionId>,
        request: Request,
        images: Option<crate::images::Plan>,
    ) -> Result<Reply> {
        let session = authorize(grant, session, &request)?;
        let request = request.project_live(grant.session.is_some() && !grant.access.history);
        // Presence and control belong to one app. Never merge app identities into
        // a shared terminal attachment, even when both apps have identical grants.
        let key = (host.addr.id, session, app);
        // Capture this call's approval generation before waiting for admission.
        // Revocation must also cancel calls that have not created a slot yet.
        let app_end = {
            let mut state = self.state.lock().unwrap();
            if self.stop.is_cancelled() {
                return Err(closed());
            }
            state.apps.entry(app).or_default().clone()
        };
        let admitted = async {
            let admission = self.admission.clone().lock_owned().await;
            self.make_room(key, admission).await
        };
        let admission = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Err(closed()),
            _ = app_end.cancelled() => return Err(Error::Denied),
            _ = crate::server::wait_expiry(grant.expires) => return Err(Error::Denied),
            admission = admitted => admission?,
        };
        let slot = {
            let mut state = self.state.lock().unwrap();
            if self.stop.is_cancelled() {
                return Err(closed());
            }
            if app_end.is_cancelled() || !grant.valid() {
                return Err(Error::Denied);
            }
            state.tick = state.tick.saturating_add(1);
            let tick = state.tick;
            let slot = state
                .slots
                .entry(key)
                .or_insert_with(|| {
                    Arc::new(Slot {
                        client: OnceCell::new(),
                        ordered: Arc::new(Mutex::new(Ownership::default())),
                        end: self.stop.child_token(),
                        users: AtomicUsize::new(0),
                        last_used: AtomicU64::new(tick),
                        collaboration: AtomicBool::new(false),
                    })
                })
                .clone();
            slot.last_used.store(tick, Ordering::Relaxed);
            slot.users.fetch_add(1, Ordering::Relaxed);
            slot
        };
        drop(admission);
        if matches!(
            &request,
            Request::Collaboration | Request::CollaborationWatch { .. } | Request::Collaborate(_)
        ) {
            // A presence connection can receive control without making another call.
            // Keep it live until its app is revoked or the host is forgotten.
            slot.collaboration.store(true, Ordering::Release);
        }
        let _pending = PendingSlot {
            broker: self,
            key,
            slot: &slot,
        };
        let work = async {
            let mut initialized = false;
            let client = slot
                .client
                .get_or_try_init(|| async {
                    let client = Client::connect_on_with_config(
                        self.endpoint.clone(),
                        host.addr.clone(),
                        self.client_config,
                    )
                    .await?;
                    if let Some(session) = session {
                        let protocol = client.negotiated_protocol().await?;
                        let attach = if protocol.capabilities.supports("controlled_attachments") {
                            Request::AttachControlled {
                                session,
                                write: grant.access.write,
                                expires: grant.expires,
                            }
                        } else {
                            if protocol.capabilities.supports("collaboration")
                                && (!grant.access.write || grant.expires.is_some())
                            {
                                return Err(Error::Invalid(
                                    "peer cannot constrain app control; upgrade the peer".into(),
                                ));
                            }
                            Request::Attach { session }
                        };
                        match client.call(attach).await? {
                            Response::Attached(id) if id == session => {}
                            _ => {
                                return Err(Error::Invalid(
                                    "unexpected attachment response".into(),
                                ));
                            }
                        }
                    }
                    initialized = true;
                    Ok::<_, Error>(client)
                })
                .await?;
            if initialized && matches!(request, Request::Attach { .. }) {
                return Ok(Reply::Terminal(Response::Attached(session.unwrap())));
            }
            if let Some(plan) = images {
                if !client
                    .negotiated_protocol()
                    .await?
                    .capabilities
                    .supports(crate::images::OPERATION)
                {
                    return Ok(Reply::Images(crate::images::Batch {
                        records: Vec::new(),
                        blobs: Default::default(),
                        ..Default::default()
                    }));
                }
                return client.image_batch(plan).await.map(Reply::Images);
            }
            // A slot never changes attachment. A watch needs no command lock and
            // cannot return data from another session while a writer is active.
            if request.is_subscription() {
                return client.call(request).await.map(Reply::Terminal);
            }
            let ownership = slot.ordered.clone().lock_owned().await;
            // Once admitted, an exchange drains even if its caller disappears.
            // Its next command must never consume the cancelled call's response.
            if !grant.valid() || app_end.is_cancelled() {
                return Err(Error::Denied);
            }
            let request = match request {
                Request::Input { id, bytes } => Request::Input {
                    id: self.input_id(app, id),
                    bytes,
                },
                Request::Key { id, event } => Request::Key {
                    id: self.input_id(app, id),
                    event,
                },
                Request::Paste {
                    id,
                    bytes,
                    approved,
                    bracketed,
                } => Request::Paste {
                    id: self.input_id(app, id),
                    bytes,
                    approved,
                    bracketed,
                },
                Request::Mouse { id, event } => Request::Mouse {
                    id: self.input_id(app, id),
                    event,
                },
                Request::Focus { id, focused } => Request::Focus {
                    id: self.input_id(app, id),
                    focused,
                },
                Request::Receipt { id } => Request::Receipt {
                    id: self.input_id(app, id),
                },
                other => other,
            };
            let (send, receive) = oneshot::channel();
            {
                let mut tasks = self.tasks.lock().unwrap();
                while tasks.try_join_next().is_some() {}
                if self.stop.is_cancelled() || slot.end.is_cancelled() {
                    return Err(closed());
                }
                let active = ActiveSlot::new(slot.clone());
                let client = client.clone();
                let end = slot.end.clone();
                let expires = grant.expires;
                tasks.spawn(async move {
                    let _active = active;
                    let response = tokio::select! {
                        biased;
                        _ = end.cancelled() => Err(closed()),
                        response = ordered_call(client, ownership, expires, request) => response,
                    };
                    // A cancelled caller has no response destination.
                    let _ = send.send(response);
                });
            }
            receive
                .await
                .unwrap_or_else(|_| Err(closed()))
                .map(Reply::Terminal)
        };
        let response = tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err(closed()),
            _ = app_end.cancelled() => Err(Error::Denied),
            _ = slot.end.cancelled() => Err(closed()),
            _ = crate::server::wait_expiry(grant.expires) => Err(Error::Denied),
            response = work => response,
        };
        if !grant.valid() || app_end.is_cancelled() {
            return Err(Error::Denied);
        }
        match response? {
            Reply::Terminal(Response::Sessions(ids)) => Ok(Reply::Terminal(Response::Sessions(
                ids.into_iter().filter(|id| grant.allows(*id)).collect(),
            ))),
            response => Ok(response),
        }
    }

    async fn make_room(
        &self,
        key: Key,
        admission: OwnedMutexGuard<()>,
    ) -> Result<OwnedMutexGuard<()>> {
        if self.state.lock().unwrap().has_room(key) {
            return Ok(admission);
        }
        let state = self.state.clone();
        let stop = self.stop.clone();
        let (send, receive) = oneshot::channel();
        {
            let mut tasks = self.tasks.lock().unwrap();
            while tasks.try_join_next().is_some() {}
            // A cancelled admission must drain its detach and finish removing the slot.
            // Holding admission until then prevents another caller from reusing that slot.
            tasks.spawn(async move {
                let result = async {
                    loop {
                        if stop.is_cancelled() {
                            return Err(closed());
                        }
                        let (idle, slot) = {
                            let state = state.lock().unwrap();
                            if state.has_room(key) {
                                return Ok(admission);
                            }
                            state
                                .slots
                                .iter()
                                .filter(|((id, _, _), slot)| *id == key.0 && slot.evictable())
                                .min_by_key(|(_, slot)| slot.last_used.load(Ordering::Relaxed))
                                .map(|(key, slot)| (*key, slot.clone()))
                                .ok_or(Error::Busy)?
                        };
                        if idle.1.is_some()
                            && let Some(client) = slot.client.get()
                        {
                            let protocol = client.negotiated_protocol().await?;
                            if protocol.capabilities.supports("controlled_attachments") {
                                // Only the host can check a handoff and detach atomically.
                                match client.call(Request::DetachIdle).await? {
                                    Response::Ok => {}
                                    Response::Attached(_) => {
                                        slot.collaboration.store(true, Ordering::Release);
                                        continue;
                                    }
                                    _ => {
                                        return Err(Error::Invalid(
                                            "unexpected idle detach response".into(),
                                        ));
                                    }
                                }
                            } else if protocol.capabilities.supports("collaboration") {
                                slot.collaboration.store(true, Ordering::Release);
                                continue;
                            }
                        }
                        {
                            let mut state = state.lock().unwrap();
                            if state
                                .slots
                                .get(&idle)
                                .is_some_and(|current| Arc::ptr_eq(current, &slot))
                            {
                                state.slots.remove(&idle);
                            }
                        }
                        close_slots(vec![slot]).await;
                    }
                }
                .await;
                let _ = send.send(result);
            });
        }
        receive.await.unwrap_or_else(|_| Err(closed()))
    }

    /// Cancel this app's calls before releasing its leases.
    /// Other apps keep their own watches and attachments.
    pub async fn revoke(&self, app: EndpointId) {
        let slots = {
            let mut state = self.state.lock().unwrap();
            if let Some(end) = state.apps.remove(&app) {
                end.cancel();
            }
            let keys = state
                .slots
                .keys()
                .filter(|(_, _, owner)| *owner == app)
                .copied()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| state.slots.remove(&key))
                .collect::<Vec<_>>()
        };
        for slot in &slots {
            slot.end.cancel();
            let mut ownership = slot.ordered.lock().await;
            ownership.writer = None;
            if let Some(client) = slot.client.get() {
                // A handoff may have granted this attachment a lease after its last
                // local call. Release with acknowledgement even without cached evidence.
                if client.call(Request::Release).await.is_err() {
                    client.disconnect().await;
                }
            }
        }
        close_slots(slots).await;
    }

    pub async fn forget(&self, host: EndpointId) {
        let slots = {
            let mut state = self.state.lock().unwrap();
            let keys = state
                .slots
                .keys()
                .filter(|(id, _, _)| *id == host)
                .copied()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| state.slots.remove(&key))
                .collect::<Vec<_>>()
        };
        close_slots(slots).await;
    }

    pub async fn shutdown(&self) {
        self.stop.cancel();
        let slots = {
            let mut state = self.state.lock().unwrap();
            for (_, end) in state.apps.drain() {
                end.cancel();
            }
            state
                .slots
                .drain()
                .map(|(_, slot)| slot)
                .collect::<Vec<_>>()
        };
        close_slots(slots).await;
        let mut tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        while tasks.join_next().await.is_some() {}
    }

    pub async fn status(&self) -> serde_json::Value {
        let slots = self
            .state
            .lock()
            .unwrap()
            .slots
            .iter()
            .map(|(key, slot)| (*key, slot.clone()))
            .collect::<Vec<_>>();
        let mut connections = Vec::with_capacity(slots.len());
        for ((host, session, app), slot) in slots {
            let mut ownership = slot.ordered.lock().await;
            let lifecycle = slot.client.get().map(|client| {
                ownership.refresh(client);
                format!("{:?}", client.lifecycle()).to_lowercase()
            });
            connections.push(serde_json::json!({
                "host": host,
                "session": session,
                "app": app,
                "lifecycle": lifecycle,
                "writer": ownership.writer.as_ref().map(|_| app),
            }));
        }
        serde_json::json!({ "connections": connections })
    }

    fn input_id(&self, app: EndpointId, id: Uuid) -> Uuid {
        let mut hash = blake3::Hasher::new_keyed(&self.input_key);
        hash.update(app.as_bytes());
        hash.update(id.as_bytes());
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&hash.finalize().as_bytes()[..16]);
        Uuid::from_bytes(bytes)
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

// Failed or cancelled dials must not accumulate entries for nonexistent sessions.
struct PendingSlot<'a> {
    broker: &'a Broker,
    key: Key,
    slot: &'a Arc<Slot>,
}

impl Drop for PendingSlot<'_> {
    fn drop(&mut self) {
        if self.slot.users.fetch_sub(1, Ordering::AcqRel) == 1 && self.slot.client.get().is_none() {
            let mut state = self.broker.state.lock().unwrap();
            if self.slot.users.load(Ordering::Acquire) == 0
                && self.slot.client.get().is_none()
                && state
                    .slots
                    .get(&self.key)
                    .is_some_and(|slot| Arc::ptr_eq(slot, self.slot))
            {
                state.slots.remove(&self.key);
            }
        }
    }
}

// A draining exchange must keep its slot pinned after its caller has gone.
struct ActiveSlot(Arc<Slot>);

impl ActiveSlot {
    fn new(slot: Arc<Slot>) -> Self {
        slot.users.fetch_add(1, Ordering::Relaxed);
        Self(slot)
    }
}

impl Drop for ActiveSlot {
    fn drop(&mut self) {
        self.0.users.fetch_sub(1, Ordering::Release);
    }
}

impl Slot {
    fn evictable(&self) -> bool {
        if self.collaboration.load(Ordering::Acquire) {
            return false;
        }
        if self.users.load(Ordering::Acquire) != 0 {
            return false;
        }
        let Ok(mut ownership) = self.ordered.try_lock() else {
            return false;
        };
        if let Some(client) = self.client.get() {
            ownership.refresh(client);
        }
        ownership.writer.is_none() && ownership.uploads.is_empty()
    }
}

async fn ordered_call(
    client: Client,
    mut ownership: OwnedMutexGuard<Ownership>,
    expires: Option<u64>,
    request: Request,
) -> Result<Response> {
    ownership.refresh(&client);
    // A cached session ID does not prove that its remote attachment still exists.
    // View validates the attachment without claiming input or changing a healthy link.
    let validated_attachment = if let Request::Attach { session } = &request {
        let validation = client.call(Request::View { since: None }).await;
        ownership.refresh(&client);
        match validation {
            Ok(Response::Update(update)) if update.cursor.session == *session => Some(*session),
            Ok(_) => {
                return Err(Error::Invalid(
                    "unexpected attachment validation response".into(),
                ));
            }
            Err(Error::Remote(_) | Error::Invalid(_)) => {
                // A failed probe cannot prove whether the remote still owns a writer.
                // Retire that connection before restoring its attachment, never its lease.
                let restored = client.reconnect().await;
                ownership.refresh(&client);
                restored?;
                Some(*session)
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    if ownership
        .writer
        .as_ref()
        .is_some_and(|writer| writer.expires.is_some_and(|expiry| expiry <= now()))
    {
        // Do not publish an unowned lease if release fails.
        if let Err(error) = client.call(Request::Release).await {
            client.disconnect().await;
            ownership.refresh(&client);
            return Err(error);
        }
        ownership.writer = None;
    }
    let needs_writer = matches!(
        &request,
        Request::Claim
            | Request::Input { .. }
            | Request::Key { .. }
            | Request::Paste { .. }
            | Request::Mouse { .. }
            | Request::Focus { .. }
            | Request::Resize { .. }
            | Request::Collaborate(
                crate::collaboration::Command::Handoff { .. }
                    | crate::collaboration::Command::DecideControl { .. }
            )
    );
    if needs_writer
        && client
            .negotiated_protocol()
            .await?
            .capabilities
            .supports("collaboration")
    {
        let snapshot = client.collaboration().await?;
        ownership.refresh(&client);
        ownership.writer = (snapshot.writer == Some(snapshot.you)).then_some(Writer { expires });
        if matches!(&request, Request::Claim)
            && snapshot.writer.is_some()
            && ownership.writer.is_none()
        {
            return Err(Error::WriterOwned);
        }
    }
    match &request {
        Request::Input { .. }
        | Request::Key { .. }
        | Request::Paste { .. }
        | Request::Mouse { .. }
        | Request::Focus { .. }
        | Request::Resize { .. }
        | Request::Collaborate(
            crate::collaboration::Command::Handoff { .. }
            | crate::collaboration::Command::DecideControl { .. },
        ) => {
            if ownership.writer.is_none() {
                return Err(Error::Denied);
            }
        }
        _ => {}
    }
    let claim = matches!(request, Request::Claim);
    let release = matches!(request, Request::Release);
    let upload = match &request {
        Request::Upload { name, finish, .. } => Some((name.clone(), *finish)),
        _ => None,
    };
    let response = match validated_attachment {
        Some(session) => Ok(Response::Attached(session)),
        None => client.call(request).await,
    };
    // Reads can reconnect. Neither a writer nor staging survives that transport.
    ownership.refresh(&client);
    if let Some((name, finish)) = upload {
        if response.is_ok() && !finish {
            ownership.uploads.insert(name);
        } else {
            ownership.uploads.remove(&name);
        }
    }
    let response = response?;
    if let Response::Collaboration(snapshot) = &response {
        ownership.writer = (snapshot.writer == Some(snapshot.you)).then_some(Writer { expires });
    }
    if claim {
        ownership.writer = Some(Writer { expires });
    } else if release {
        ownership.writer = None;
    }
    Ok(response)
}
impl Ownership {
    fn refresh(&mut self, client: &Client) {
        let lifecycle = self
            .lifecycle
            .get_or_insert_with(|| client.subscribe_lifecycle());
        if lifecycle.has_changed().unwrap_or(true) || *lifecycle.borrow() != Lifecycle::Connected {
            self.writer = None;
            self.uploads.clear();
            lifecycle.borrow_and_update();
        }
    }
}

fn authorize(
    grant: &Grant,
    session: Option<SessionId>,
    request: &Request,
) -> Result<Option<SessionId>> {
    if matches!(
        request,
        Request::AttachControlled { .. } | Request::DetachIdle
    ) {
        return Err(Error::Invalid(
            "the broker manages attachment control limits".into(),
        ));
    }
    if !grant.valid() {
        return Err(Error::Denied);
    }
    request.authorize(grant.access, grant.session)?;
    if request.is_file() {
        return Ok(None);
    }
    if matches!(request, Request::List) {
        return Ok(None);
    }
    let session = match request {
        Request::Attach { session: attached } => {
            if session.is_some_and(|session| session != *attached) {
                return Err(Error::Invalid(
                    "attachment does not match selected session".into(),
                ));
            }
            *attached
        }
        _ => session.ok_or_else(|| Error::Invalid("select a session first".into()))?,
    };
    if !grant.allows(session) {
        return Err(Error::Denied);
    }
    if let Request::Watch { since } | Request::ViewWatch { since } = request {
        if since.session != session {
            return Err(Error::Invalid(
                "watch cursor belongs to another session".into(),
            ));
        }
    }
    Ok(Some(session))
}

async fn close_slots(slots: Vec<Arc<Slot>>) {
    for slot in &slots {
        slot.end.cancel();
    }
    for slot in slots {
        if let Some(client) = slot.client.get() {
            client.close().await;
        }
    }
}

fn closed() -> Error {
    Error::Disconnected("broker connection is closed".into())
}
