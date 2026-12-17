//! Approved applications use only their own key and the public loopback endpoint.

use crate::{
    KeyInput, RemoteError, RemoteInputStatus, RemoteObservation,
    remote::{SharedReplica, input_status, invalid, owner::Owner, remote},
};
use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc, time::Duration};
use terminal_engine_remote::{
    EndpointAddr, EndpointId, SecretKey, SessionId, device::DeviceClient as NativeClient,
};
use tokio::sync::Mutex;
mod artifacts;
mod target;
pub use target::*;

type Result<T, E = RemoteError> = std::result::Result<T, E>;
type Replicas = RefCell<HashMap<(EndpointId, SessionId), Rc<SharedReplica>>>;

/// An application's private identity, not a device or owner credential.
#[derive(uniffi::Object)]
pub struct DeviceAppKey {
    native: SecretKey,
}

#[uniffi::export]
impl DeviceAppKey {
    #[uniffi::constructor]
    pub fn generate() -> Arc<Self> {
        Arc::new(Self {
            native: SecretKey::generate(),
        })
    }

    #[uniffi::constructor]
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Arc<Self>> {
        let bytes: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| invalid("application key must contain exactly 32 bytes"))?;
        Ok(Arc::new(Self {
            native: SecretKey::from_bytes(&bytes),
        }))
    }

    pub fn id(&self) -> String {
        self.native.public().to_string()
    }

    /// Store these bytes privately. Only this application's identity is exported.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.native.to_bytes().to_vec()
    }
}

/// The device's public local listener identity and one loopback socket address.
/// The connection authenticates endpoint_id; relay and non-loopback routes are forbidden.
#[derive(Clone, uniffi::Record)]
pub struct DeviceEndpoint {
    pub endpoint_id: String,
    pub address: String,
}

impl DeviceEndpoint {
    fn native(self) -> Result<EndpointAddr> {
        let id: EndpointId = self.endpoint_id.parse().map_err(invalid)?;
        let socket: std::net::SocketAddr = self.address.parse().map_err(invalid)?;
        if !socket.ip().is_loopback() {
            return Err(invalid("device endpoint must be a loopback socket"));
        }
        Ok(EndpointAddr::from(id).with_ip_addr(socket))
    }
}

/// Read only the public control endpoint file, not the device state directory.
#[uniffi::export]
pub fn device_endpoint_from_file(path: String) -> Result<DeviceEndpoint> {
    let bytes = std::fs::read(path).map_err(invalid)?;
    let address: EndpointAddr = serde_json::from_slice(&bytes).map_err(invalid)?;
    if address.addrs.len() != 1 {
        return Err(invalid("device endpoint must contain one loopback socket"));
    }
    let socket = address
        .ip_addrs()
        .next()
        .filter(|socket| socket.ip().is_loopback())
        .ok_or_else(|| invalid("device endpoint must be a loopback socket"))?;
    Ok(DeviceEndpoint {
        endpoint_id: address.id.to_string(),
        address: socket.to_string(),
    })
}

#[derive(uniffi::Record)]
pub struct DeviceHost {
    pub host_id: String,
    pub name: String,
}

/// A session is scoped to its host. Neither field grants permission.
#[derive(Clone, uniffi::Record)]
pub struct DeviceSession {
    pub host_id: String,
    pub session_id: String,
}

impl DeviceSession {
    fn native(self) -> Result<(EndpointId, SessionId)> {
        let host = self.host_id.parse().map_err(invalid)?;
        let session =
            serde_json::from_value(serde_json::Value::String(self.session_id)).map_err(invalid)?;
        Ok((host, session))
    }
}

/// Fresh, authenticated discovery metadata. Contains no terminal content or paths.
#[cfg(feature = "directory")]
#[derive(uniffi::Record)]
pub struct DeviceDirectoryEntry {
    pub host_id: String,
    pub sessions: Vec<DeviceSession>,
    pub expires: u64,
}

struct State {
    client: Arc<NativeClient>,
    replicas: Replicas,
    targets: RefCell<HashMap<(EndpointId, SessionId), Rc<target::TargetState>>>,
}

impl State {
    fn replica(&self, host: EndpointId, session: SessionId) -> Rc<SharedReplica> {
        self.replicas
            .borrow_mut()
            .entry((host, session))
            .or_insert_with(|| Rc::new(SharedReplica::new(Some(session))))
            .clone()
    }
}

/// Blocking calls run on one owned async thread, never on a foreign runtime.
/// No administrative methods or device credentials cross this application API.
#[derive(uniffi::Object)]
pub struct DeviceClient {
    id: String,
    owner: Arc<Owner<State>>,
}

#[uniffi::export]
impl DeviceClient {
    #[uniffi::constructor]
    pub fn connect(endpoint: DeviceEndpoint, app_key: Arc<DeviceAppKey>) -> Result<Arc<Self>> {
        let address = endpoint.native()?;
        let id = app_key.id();
        let key = app_key.native.clone();
        let owner = Owner::start(
            "terminal-device-binding",
            move || async move {
                Ok(State {
                    client: Arc::new(NativeClient::new(address, key).await.map_err(remote)?),
                    replicas: RefCell::new(HashMap::new()),
                    targets: RefCell::new(HashMap::new()),
                })
            },
            |state| async move { state.client.close().await },
        )?;
        Ok(Arc::new(Self {
            id,
            owner: Arc::new(owner),
        }))
    }

    pub fn id(&self) -> String {
        self.id.clone()
    }

    pub fn hosts(&self) -> Result<Vec<DeviceHost>> {
        self.owner.run(|state| async move {
            let mut hosts: Vec<_> = state
                .client
                .hosts()
                .await
                .map_err(remote)?
                .into_iter()
                .map(|(id, name)| DeviceHost {
                    host_id: id.to_string(),
                    name,
                })
                .collect();
            hosts.sort_unstable_by(|a, b| a.host_id.cmp(&b.host_id));
            Ok(hosts)
        })
    }

    pub fn sessions(&self, host_id: String) -> Result<Vec<DeviceSession>> {
        let host: EndpointId = host_id.parse().map_err(invalid)?;
        self.owner.run(move |state| async move {
            Ok(state
                .client
                .sessions(host)
                .await
                .map_err(remote)?
                .into_iter()
                .map(|id| DeviceSession {
                    host_id: host.to_string(),
                    session_id: id.to_string(),
                })
                .collect())
        })
    }

    /// Synchronize a native replica. Each host/session pair has independent state.
    pub fn sync(&self, session: DeviceSession) -> Result<RemoteObservation> {
        self.synchronize(session, None)
    }

    /// Wait for a change without polling. The first watch returns an initial image.
    /// A timeout cancels this watch, not the application connection.
    pub fn watch(&self, session: DeviceSession, timeout_ms: u32) -> Result<RemoteObservation> {
        if timeout_ms == 0 {
            return Err(invalid("watch timeout must be greater than zero"));
        }
        self.synchronize(session, Some(Duration::from_millis(u64::from(timeout_ms))))
    }

    /// Observation never grants a writer lease. Claim it explicitly before input.
    pub fn claim(&self, session: DeviceSession) -> Result<()> {
        let (host, session) = session.native()?;
        self.owner.run(move |state| async move {
            state.client.claim(host, session).await.map_err(remote)
        })
    }

    /// Reuse the UUID for receipt lookup, never for automatic input replay.
    /// Admission and OS delivery do not prove that the child processed input.
    pub fn input(
        &self,
        session: DeviceSession,
        input_id: String,
        bytes: Vec<u8>,
    ) -> Result<RemoteInputStatus> {
        let (host, session) = session.native()?;
        let id = input_id.parse().map_err(invalid)?;
        self.owner.run(move |state| async move {
            Ok(input_status(
                state
                    .client
                    .input(host, session, id, bytes)
                    .await
                    .map_err(remote)?,
            ))
        })
    }

    /// Encode once with live host modes. Claim the session's writer lease first.
    /// Use a fresh UUID for each intentional key; query receipt after uncertainty.
    pub fn key(
        &self,
        session: DeviceSession,
        input_id: String,
        event: KeyInput,
    ) -> Result<RemoteInputStatus> {
        let (host, session) = session.native()?;
        let id = input_id.parse().map_err(invalid)?;
        let event = event.native().map_err(invalid)?;
        self.owner.run(move |state| async move {
            Ok(input_status(
                state
                    .client
                    .key(host, session, id, event)
                    .await
                    .map_err(remote)?,
            ))
        })
    }

    pub fn receipt(&self, session: DeviceSession, input_id: String) -> Result<RemoteInputStatus> {
        let (host, session) = session.native()?;
        let id = input_id.parse().map_err(invalid)?;
        self.owner.run(move |state| async move {
            Ok(input_status(
                state
                    .client
                    .receipt(host, session, id)
                    .await
                    .map_err(remote)?,
            ))
        })
    }

    pub fn resize(&self, session: DeviceSession, columns: u32, rows: u32) -> Result<()> {
        let (host, session) = session.native()?;
        self.owner.run(move |state| async move {
            state
                .client
                .resize(host, session, columns, rows)
                .await
                .map_err(remote)
        })
    }

    pub fn release(&self, session: DeviceSession) -> Result<()> {
        let (host, session) = session.native()?;
        self.owner.run(move |state| async move {
            state.client.release(host, session).await.map_err(remote)
        })
    }

    /// Inspect only cached local evidence for a host/session pair, without network work.
    /// Missing replica or target evidence is null, never an inferred lease or attachment.
    /// The device broker's remote routes and resource pressure are not measured here.
    pub fn diagnostics_json(&self, session: DeviceSession) -> Result<String> {
        let (host, session) = session.native()?;
        let mut snapshot = self.owner.run(move |state| async move {
            let replica = state
                .replicas
                .borrow()
                .get(&(host, session))
                .map(|replica| replica.diagnostics())
                .transpose()?;
            let target = state
                .targets
                .borrow()
                .get(&(host, session))
                .map(|target| target.diagnostics())
                .transpose()?;
            Ok(serde_json::json!({
                "scope": "device_session",
                "replica": replica,
                "target": target,
            }))
        })?;
        snapshot["request_queue"] = self.owner.queue_pressure();
        serde_json::to_string(&snapshot).map_err(crate::remote::failed)
    }

    /// Cancel blocked watches and join the owned runtime. Safe to call repeatedly.
    pub fn shutdown(&self) -> Result<()> {
        self.owner.close()
    }
}

impl DeviceClient {
    fn synchronize(
        &self,
        session: DeviceSession,
        deadline: Option<Duration>,
    ) -> Result<RemoteObservation> {
        let (host, session) = session.native()?;
        self.owner.run(move |state| async move {
            let replica = state.replica(host, session);
            let synchronize = replica.synchronize(deadline.is_some(), |request| {
                state.client.remote(host, Some(session), request)
            });
            match deadline {
                Some(deadline) => tokio::time::timeout(deadline, synchronize)
                    .await
                    .map_err(|_| RemoteError::TimedOut)?,
                None => synchronize.await,
            }
        })
    }
}

#[cfg(feature = "directory")]
#[uniffi::export]
impl DeviceClient {
    pub fn directory(&self, host_id: String) -> Result<DeviceDirectoryEntry> {
        let host: EndpointId = host_id.parse().map_err(invalid)?;
        self.owner.run(move |state| async move {
            let entry = state.client.directory(host).await.map_err(remote)?;
            Ok(entry.into())
        })
    }

    /// Wait for directory changes without polling. A timeout cancels only this wait.
    pub fn watch_directory(
        &self,
        previous: DeviceDirectoryEntry,
        timeout_ms: u32,
    ) -> Result<DeviceDirectoryEntry> {
        if timeout_ms == 0 {
            return Err(invalid("watch timeout must be greater than zero"));
        }
        let host = previous.host_id.parse().map_err(invalid)?;
        let sessions = previous
            .sessions
            .into_iter()
            .map(|s| {
                let (peer, session) = s.native()?;
                if peer != host {
                    return Err(invalid("session belongs to another host"));
                }
                Ok(session)
            })
            .collect::<Result<Vec<_>>>()?;
        let previous = terminal_engine_remote::device::DirectoryEntry {
            host,
            sessions,
            expires: previous.expires,
        };
        self.owner.run(move |state| async move {
            let wait = state.client.watch_directory(&previous);
            let entry = tokio::time::timeout(Duration::from_millis(timeout_ms.into()), wait)
                .await
                .map_err(|_| RemoteError::TimedOut)?
                .map_err(remote)?;
            Ok(entry.into())
        })
    }
}

#[cfg(feature = "directory")]
impl From<terminal_engine_remote::device::DirectoryEntry> for DeviceDirectoryEntry {
    fn from(entry: terminal_engine_remote::device::DirectoryEntry) -> Self {
        let host_id = entry.host.to_string();
        let sessions = entry
            .sessions
            .into_iter()
            .map(|id| DeviceSession {
                host_id: host_id.clone(),
                session_id: id.to_string(),
            })
            .collect();
        Self {
            host_id,
            sessions,
            expires: entry.expires,
        }
    }
}

#[cfg(test)]
mod tests;
