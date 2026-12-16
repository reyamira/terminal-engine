//! Shares fixed-session connections without sharing an app's writer authority.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::sync::{Mutex, OnceCell, watch};
use tokio_util::sync::CancellationToken;

use crate::{Client, EndpointId, Error, Lifecycle, Request, Response, Result, SessionId, Uuid};

use super::{Contact, Grant, now};

#[cfg(test)]
mod tests;

type Key = (EndpointId, Option<SessionId>, Option<EndpointId>);

/// App identities and grants must come from the authenticated local control service.
pub struct Broker {
    endpoint: iroh::Endpoint,
    state: StdMutex<State>,
    stop: CancellationToken,
    input_key: [u8; 32],
}

#[derive(Default)]
struct State {
    slots: HashMap<Key, Arc<Slot>>,
    apps: HashMap<EndpointId, CancellationToken>,
}

struct Slot {
    client: OnceCell<Client>,
    ordered: Mutex<Ownership>,
    end: CancellationToken,
    users: AtomicUsize,
}

#[derive(Default)]
struct Ownership {
    writer: Option<Writer>,
    lifecycle: Option<watch::Receiver<Lifecycle>>,
}

struct Writer {
    app: EndpointId,
    expires: Option<u64>,
}

impl Broker {
    pub fn new(endpoint: iroh::Endpoint) -> Self {
        let input_key = blake3::derive_key(
            "terminal-engine device broker input v1",
            &endpoint.secret_key().to_bytes(),
        );
        Self {
            endpoint,
            state: StdMutex::new(State::default()),
            stop: CancellationToken::new(),
            input_key,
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
        let session = authorize(grant, session, &request)?;
        let request = if grant.session.is_some() && !grant.access.history {
            match request {
                Request::Sync { since } => Request::View { since },
                Request::Watch { since } => Request::ViewWatch { since },
                other => other,
            }
        } else {
            request
        };
        // File staging belongs to a connection, so each app gets its own.
        let file_app =
            matches!(&request, Request::Download { .. } | Request::Upload { .. }).then_some(app);
        let key = (host.addr.id, session, file_app);
        let (slot, app_end) = {
            let mut state = self.state.lock().unwrap();
            if self.stop.is_cancelled() {
                return Err(closed());
            }
            let app_end = state.apps.entry(app).or_default().clone();
            let slot = state
                .slots
                .entry(key)
                .or_insert_with(|| {
                    Arc::new(Slot {
                        client: OnceCell::new(),
                        ordered: Mutex::new(Ownership::default()),
                        end: self.stop.child_token(),
                        users: AtomicUsize::new(0),
                    })
                })
                .clone();
            slot.users.fetch_add(1, Ordering::Relaxed);
            (slot, app_end)
        };
        let _pending = PendingSlot {
            broker: self,
            key,
            slot: &slot,
        };
        let work = async {
            let client = slot
                .client
                .get_or_try_init(|| async {
                    let client =
                        Client::connect_on(self.endpoint.clone(), host.addr.clone()).await?;
                    if let Some(session) = session {
                        match client.call(Request::Attach { session }).await? {
                            Response::Attached(id) if id == session => {}
                            _ => {
                                return Err(Error::Invalid(
                                    "unexpected attachment response".into(),
                                ));
                            }
                        }
                    }
                    Ok::<_, Error>(client)
                })
                .await?;
            if matches!(request, Request::Attach { .. }) {
                return Ok(Response::Attached(session.unwrap()));
            }
            // A slot never changes attachment. A watch needs no command lock and
            // cannot return data from another session while a writer is active.
            if matches!(request, Request::Watch { .. } | Request::ViewWatch { .. }) {
                return client.call(request).await;
            }
            let mut ownership = slot.ordered.lock().await;
            ownership.refresh(client);
            if ownership
                .writer
                .as_ref()
                .is_some_and(|writer| writer.expires.is_some_and(|expiry| expiry <= now()))
            {
                ownership.writer = None;
                // Clear the shared remote lease before another app can use it.
                client.call(Request::Release).await?;
            }
            match &request {
                Request::Claim => {
                    if ownership
                        .writer
                        .as_ref()
                        .is_some_and(|writer| writer.app != app)
                    {
                        return Err(Error::Busy);
                    }
                }
                Request::Release | Request::Input { .. } | Request::Resize { .. } => {
                    if ownership
                        .writer
                        .as_ref()
                        .is_none_or(|writer| writer.app != app)
                    {
                        return Err(Error::Denied);
                    }
                }
                _ => {}
            }
            let claim = matches!(request, Request::Claim);
            let release = matches!(request, Request::Release);
            let request = match request {
                Request::Input { id, bytes } => Request::Input {
                    id: self.input_id(app, id),
                    bytes,
                },
                Request::Receipt { id } => Request::Receipt {
                    id: self.input_id(app, id),
                },
                other => other,
            };
            let response = client.call(request).await?;
            // A read may reconnect. Do not retain the old connection's lease.
            ownership.refresh(client);
            if claim {
                ownership.writer = Some(Writer {
                    app,
                    expires: grant.expires,
                });
            } else if release {
                ownership.writer = None;
            }
            if let Response::Sessions(ids) = response {
                Ok(Response::Sessions(
                    ids.into_iter().filter(|id| grant.allows(*id)).collect(),
                ))
            } else {
                Ok(response)
            }
        };
        let response = tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err(closed()),
            _ = app_end.cancelled() => Err(Error::Denied),
            _ = slot.end.cancelled() => Err(closed()),
            _ = expiry(grant.expires) => Err(Error::Denied),
            response = work => response,
        };
        if !grant.valid() || app_end.is_cancelled() {
            return Err(Error::Denied);
        }
        response
    }

    /// Cancel this app's calls before releasing its leases. Other apps keep
    /// their watches and attachments on the same connections.
    pub async fn revoke(&self, app: EndpointId) {
        let (slots, files) = {
            let mut state = self.state.lock().unwrap();
            if let Some(end) = state.apps.remove(&app) {
                end.cancel();
            }
            let keys = state
                .slots
                .keys()
                .filter(|(_, _, owner)| *owner == Some(app))
                .copied()
                .collect::<Vec<_>>();
            let files = keys
                .into_iter()
                .filter_map(|key| state.slots.remove(&key))
                .collect::<Vec<_>>();
            (state.slots.values().cloned().collect::<Vec<_>>(), files)
        };
        close_slots(files).await;
        for slot in slots {
            let mut ownership = slot.ordered.lock().await;
            if ownership
                .writer
                .as_ref()
                .is_some_and(|writer| writer.app == app)
            {
                ownership.writer = None;
                if let Some(client) = slot.client.get() {
                    // If release fails, disconnect still prevents lease reuse.
                    if client.call(Request::Release).await.is_err() {
                        client.disconnect().await;
                    }
                }
            }
        }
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
                "writer": ownership.writer.as_ref().map(|writer| writer.app),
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
impl Ownership {
    fn refresh(&mut self, client: &Client) {
        let lifecycle = self
            .lifecycle
            .get_or_insert_with(|| client.subscribe_lifecycle());
        if lifecycle.has_changed().unwrap_or(true) || *lifecycle.borrow() != Lifecycle::Connected {
            self.writer = None;
            lifecycle.borrow_and_update();
        }
    }
}

fn authorize(
    grant: &Grant,
    session: Option<SessionId>,
    request: &Request,
) -> Result<Option<SessionId>> {
    if !grant.valid() {
        return Err(Error::Denied);
    }
    if matches!(request, Request::Download { .. } | Request::Upload { .. }) {
        if grant.session.is_some() || !grant.access.files {
            return Err(Error::Denied);
        }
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
    if matches!(
        request,
        Request::Claim
            | Request::Release
            | Request::Input { .. }
            | Request::Receipt { .. }
            | Request::Resize { .. }
    ) && !grant.access.write
    {
        return Err(Error::Denied);
    }
    if (matches!(request, Request::History { .. } | Request::Checkpoint) || request.is_artifact())
        && !grant.access.history
    {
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

async fn expiry(expires: Option<u64>) {
    match expires {
        Some(expires) => {
            let elapsed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            tokio::time::sleep(Duration::from_secs(expires).saturating_sub(elapsed)).await;
        }
        None => std::future::pending().await,
    }
}

fn closed() -> Error {
    Error::Disconnected("broker connection is closed".into())
}
