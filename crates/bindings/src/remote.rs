//! Remote clients keep network futures and the native replica on one owned thread.
pub use crate::key::*;
use crate::{InputDelivery, InputReceipt, Observation, owner::convert_observation};
use std::{future::Future, rc::Rc, sync::Arc, time::Duration};
use terminal_engine_remote::{
    Client, Cursor, EndpointAddr, EndpointId, InputStatus, Network, Replica, Request, Response,
    SecretKey, SyncOutcome, Uuid,
};
use tokio::sync::Mutex as AsyncMutex;

mod artifacts;
pub(crate) mod owner;
mod replica;
pub(crate) use replica::SharedReplica;
mod semantic;
pub use semantic::*;

type Result<T, E = RemoteError> = std::result::Result<T, E>;
type ReplicaOwner = Rc<SharedReplica>;

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum RemoteError {
    #[error("invalid remote request or configuration: {detail}")]
    Invalid { detail: String },
    #[error("remote engine operation failed: {detail}")]
    Engine {
        category: crate::EngineErrorCategory,
        detail: String,
    },
    #[error("remote operation failed: {detail}")]
    Failed { detail: String },
    /// Input might have reached the host. Query its UUID; do not send it again automatically.
    #[error("remote operation has an uncertain outcome: {detail}")]
    Uncertain { detail: String },
    #[error("remote client is closed")]
    Closed,
    #[error("remote client request queue is full")]
    Overloaded,
    #[error("remote watch timed out")]
    TimedOut,
    #[error("remote access denied")]
    Denied,
    #[error("remote service is busy")]
    Busy,
    #[error("remote checkpoint failed: {detail}")]
    Persistence {
        category: PersistenceErrorCategory,
        detail: String,
    },
}

#[derive(Debug, uniffi::Enum)]
pub enum PersistenceErrorCategory {
    InvalidEnvelope,
    UnsupportedVersion,
    IncompatibleNative,
    Integrity,
    LimitExceeded,
    Compression,
    MissingBase,
    InvalidDelta,
    NativeSnapshot,
}

pub(crate) fn failed(error: impl std::fmt::Display) -> RemoteError {
    RemoteError::Failed {
        detail: error.to_string(),
    }
}

pub(crate) fn remote(error: terminal_engine_remote::Error) -> RemoteError {
    match error {
        terminal_engine_remote::Error::Invalid(detail) => RemoteError::Invalid { detail },
        terminal_engine_remote::Error::Denied => RemoteError::Denied,
        terminal_engine_remote::Error::Busy | terminal_engine_remote::Error::WriterOwned => {
            RemoteError::Busy
        }
        terminal_engine_remote::Error::Persistence(error) => {
            use terminal_engine::persistence::ErrorKind;
            let category = match error.kind {
                ErrorKind::InvalidEnvelope => PersistenceErrorCategory::InvalidEnvelope,
                ErrorKind::UnsupportedVersion => PersistenceErrorCategory::UnsupportedVersion,
                ErrorKind::IncompatibleNative => PersistenceErrorCategory::IncompatibleNative,
                ErrorKind::Integrity => PersistenceErrorCategory::Integrity,
                ErrorKind::LimitExceeded => PersistenceErrorCategory::LimitExceeded,
                ErrorKind::Compression => PersistenceErrorCategory::Compression,
                ErrorKind::MissingBase => PersistenceErrorCategory::MissingBase,
                ErrorKind::InvalidDelta => PersistenceErrorCategory::InvalidDelta,
                ErrorKind::NativeSnapshot => PersistenceErrorCategory::NativeSnapshot,
                _ => return failed(error),
            };
            RemoteError::Persistence {
                category,
                detail: error.message,
            }
        }
        terminal_engine_remote::Error::Uncertain(detail) => RemoteError::Uncertain { detail },
        terminal_engine_remote::Error::Engine(error) => match crate::engine(error) {
            crate::BindingError::Engine { category, detail } => {
                RemoteError::Engine { category, detail }
            }
            error => failed(error),
        },
        error => failed(error),
    }
}

pub(crate) fn invalid(error: impl std::fmt::Display) -> RemoteError {
    RemoteError::Invalid {
        detail: error.to_string(),
    }
}

/// The key is exactly 32 raw bytes. Store it privately; it identifies this client.
/// No public relay, discovery service, or permission is enabled implicitly.
#[derive(uniffi::Record)]
pub struct RemoteOptions {
    pub secret_key: Vec<u8>,
    pub host_id: String,
    pub direct_addresses: Vec<String>,
    pub relay_url: Option<String>,
}

#[derive(uniffi::Record)]
pub struct RemoteCursor {
    pub session_id: String,
    pub sequence: u64,
}

/// A full checkpoint replaces the local session and invalidates derived handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RemoteSyncOutcome {
    Full,
    Delta,
    Unchanged,
}

#[derive(uniffi::Record)]
pub struct RemoteObservation {
    pub cursor: RemoteCursor,
    pub outcome: RemoteSyncOutcome,
    pub observation: Observation,
}

#[derive(uniffi::Enum)]
pub enum RemoteInputStatus {
    Unknown,
    Accepted {
        receipt: Arc<InputReceipt>,
        delivery: InputDelivery,
    },
}

#[uniffi::export]
pub fn remote_generate_secret_key() -> Vec<u8> {
    SecretKey::generate().to_bytes().to_vec()
}

#[uniffi::export]
pub fn remote_input_id() -> String {
    Uuid::new_v4().to_string()
}

/// Blocking foreign calls never enter or drop a Tokio runtime on the caller's thread.
/// Shutdown cancels pending watches, closes the connection, and joins the owner.
#[derive(uniffi::Object)]
pub struct RemoteClient {
    id: String,
    owner: owner::Owner<(Arc<Client>, ReplicaOwner)>,
}

#[uniffi::export]
impl RemoteClient {
    #[uniffi::constructor]
    pub fn connect(options: RemoteOptions) -> Result<Arc<Self>> {
        let key: [u8; 32] = options
            .secret_key
            .as_slice()
            .try_into()
            .map_err(|_| invalid("secret key must contain exactly 32 bytes"))?;
        let secret = SecretKey::from_bytes(&key);
        let id: EndpointId = options.host_id.parse().map_err(invalid)?;
        let mut address = EndpointAddr::from(id);
        for address_string in options.direct_addresses {
            address = address.with_ip_addr(address_string.parse().map_err(invalid)?);
        }
        let mut network = Network::direct(secret);
        if let Some(url) = options.relay_url {
            network.relays.push(url.parse().map_err(invalid)?);
            address = address.with_relay_url(network.relays[0].clone());
        }
        let id = network.secret.public().to_string();
        let owner = owner::Owner::start(
            "terminal-remote-binding",
            move || async move {
                let client = Client::connect(network, address).await.map_err(remote)?;
                Ok((Arc::new(client), Rc::new(SharedReplica::new(None))))
            },
            |state| async move { state.0.close().await },
        )?;
        Ok(Arc::new(Self { id, owner }))
    }

    pub fn id(&self) -> String {
        self.id.clone()
    }

    pub fn list_sessions(&self) -> Result<Vec<String>> {
        self.run(|client, _| async move {
            match client.call(Request::List).await.map_err(remote)? {
                Response::Sessions(ids) => Ok(ids.into_iter().map(|id| id.to_string()).collect()),
                response => Err(unexpected(response)),
            }
        })
    }

    /// Attaching never grants a writer lease. Call claim explicitly to control input.
    pub fn attach(&self, session_id: String) -> Result<()> {
        let session =
            serde_json::from_value(serde_json::Value::String(session_id)).map_err(invalid)?;
        self.run(move |client, replica| async move {
            let _attachment = replica.attachment.lock().await;
            match client
                .call(Request::Attach { session })
                .await
                .map_err(remote)?
            {
                Response::Attached(session) => {
                    replica.reset(Some(session));
                    Ok(())
                }
                response => Err(unexpected(response)),
            }
        })
    }

    pub fn claim(&self) -> Result<()> {
        self.command(Request::Claim)
    }

    pub fn release(&self) -> Result<()> {
        self.command(Request::Release)
    }

    /// A caller-chosen UUID permits receipt lookup after connection loss.
    /// Admission and OS delivery do not prove that the child processed input.
    pub fn send(&self, input_id: String, bytes: Vec<u8>) -> Result<RemoteInputStatus> {
        let id = input_id.parse().map_err(invalid)?;
        self.input(Request::Input { id, bytes })
    }

    /// Encode using live host modes. Query the UUID after uncertainty, never replay.
    pub fn key(&self, input_id: String, event: KeyInput) -> Result<RemoteInputStatus> {
        let id = input_id.parse().map_err(invalid)?;
        let event = event.native().map_err(invalid)?;
        self.run(move |client, _| async move {
            Ok(input_status(client.key(id, event).await.map_err(remote)?))
        })
    }

    pub fn receipt(&self, input_id: String) -> Result<RemoteInputStatus> {
        let id = input_id.parse().map_err(invalid)?;
        self.input(Request::Receipt { id })
    }

    pub fn resize(&self, columns: u32, rows: u32) -> Result<()> {
        self.command(Request::Resize { columns, rows })
    }

    /// Decode the shared protocol into the same native terminal used by local sessions.
    /// The initial full image includes retained terminal text and can contain secrets.
    pub fn observe(&self) -> Result<RemoteObservation> {
        self.run(|client, replica| async move {
            replica
                .synchronize(false, |request| client.call(request))
                .await
        })
    }

    /// Wait without polling. The first call returns an initial observation immediately.
    /// Timeout cancels only this watch; shutdown also releases blocked callers.
    pub fn watch(&self, timeout_ms: u32) -> Result<RemoteObservation> {
        if timeout_ms == 0 {
            return Err(invalid("watch timeout must be greater than zero"));
        }
        self.run(move |client, replica| async move {
            tokio::time::timeout(
                Duration::from_millis(u64::from(timeout_ms)),
                replica.synchronize(true, |request| client.call(request)),
            )
            .await
            .map_err(|_| RemoteError::TimedOut)?
        })
    }

    /// Returns the shared protocol's history JSON, including structured command output.
    pub fn history_json(&self, after: Option<u64>, limit: u32) -> Result<String> {
        self.run(move |client, _| async move {
            match client
                .call(Request::History { after, limit })
                .await
                .map_err(remote)?
            {
                Response::History(history) => serde_json::to_string(&history).map_err(failed),
                response => Err(unexpected(response)),
            }
        })
    }

    pub fn checkpoint(&self) -> Result<Vec<u8>> {
        self.run(|client, _| async move {
            match client.call(Request::Checkpoint).await.map_err(remote)? {
                Response::Checkpoint(bytes) => Ok(bytes),
                response => Err(unexpected(response)),
            }
        })
    }

    pub fn download(&self, name: String, destination: String) -> Result<()> {
        self.run(move |client, _| async move {
            client
                .download(&name, std::path::Path::new(&destination))
                .await
                .map_err(remote)
        })
    }

    pub fn upload(&self, source: String, name: String) -> Result<()> {
        self.run(move |client, _| async move {
            client
                .upload(std::path::Path::new(&source), &name)
                .await
                .map_err(remote)
        })
    }

    /// Privacy-safe connection evidence and local replica counters, without network requests.
    /// Missing transport evidence is unavailable, not proof of a disconnected writer.
    /// Replica pressure belongs to this process, never the live host.
    pub fn diagnostics_json(&self) -> Result<String> {
        let mut snapshot = self.run(|client, replica| async move {
            Ok(serde_json::json!({
                "scope": "remote_client",
                "connection": client.diagnostics().await,
                "replica": replica.diagnostics()?,
            }))
        })?;
        snapshot["request_queue"] = self.owner.queue_pressure();
        serde_json::to_string(&snapshot).map_err(failed)
    }

    /// Canonical negotiated version and capabilities, not assumed host support.
    pub fn negotiated_protocol_json(&self) -> Result<String> {
        self.run(|client, _| async move {
            let protocol = client.negotiated_protocol().await.map_err(remote)?;
            serde_json::to_string(&protocol).map_err(failed)
        })
    }

    /// Notify native transport of a host network-change event. No polling timer is started.
    pub fn network_change(&self) -> Result<()> {
        self.run(|client, _| async move { client.network_change().await.map_err(remote) })
    }

    /// Notify Iroh after suspend. Reattach a lost connection without replaying input.
    pub fn resume(&self) -> Result<()> {
        self.run(|client, _| async move { client.resume().await.map_err(remote) })
    }

    /// Drop the transport, preserving identity and attachment for explicit reconnect.
    /// Writer authority is not restored, and pending input must never be replayed.
    pub fn disconnect(&self) -> Result<()> {
        self.run(|client, _| async move {
            client.disconnect().await;
            Ok(())
        })
    }

    /// Reconnect restores the attachment, never the writer lease or uncertain input.
    pub fn reconnect(&self) -> Result<()> {
        self.run(|client, _| async move { client.reconnect().await.map_err(remote) })
    }

    pub fn shutdown(&self) -> Result<()> {
        self.close()
    }
}

impl RemoteClient {
    fn run<T, F, Fut>(&self, operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Client>, ReplicaOwner) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + 'static,
    {
        self.owner
            .run(move |state| operation(state.0.clone(), state.1.clone()))
    }

    fn command(&self, request: Request) -> Result<()> {
        self.run(move |client, _| async move {
            match client.call(request).await.map_err(remote)? {
                Response::Ok => Ok(()),
                response => Err(unexpected(response)),
            }
        })
    }

    fn input(&self, request: Request) -> Result<RemoteInputStatus> {
        self.run(move |client, _| async move {
            match client.call(request).await.map_err(remote)? {
                Response::Input(status) => Ok(input_status(status)),
                response => Err(unexpected(response)),
            }
        })
    }

    fn close(&self) -> Result<()> {
        self.owner.close()
    }
}

pub(crate) fn input_status(status: InputStatus) -> RemoteInputStatus {
    match status {
        InputStatus::Unknown => RemoteInputStatus::Unknown,
        InputStatus::Accepted { receipt, delivery } => RemoteInputStatus::Accepted {
            receipt: Arc::new(InputReceipt { native: receipt }),
            delivery,
        },
        _ => RemoteInputStatus::Unknown,
    }
}

pub(crate) fn replica_observation(
    replica: &mut Replica,
    outcome: SyncOutcome,
) -> Result<RemoteObservation> {
    let Cursor { session, sequence } = replica
        .cursor()
        .ok_or_else(|| failed("missing remote cursor"))?;
    let native =
        terminal_engine::automation::Observation::capture(replica.session().map_err(remote)?)
            .map_err(|error| remote(error.into()))?;
    let mut observation = convert_observation(native);
    observation.session_id = session.to_string();
    observation.alive = !replica.is_exited();
    observation.output_drained = replica.output_drained();
    observation.exit_code = replica.exit_code();
    Ok(RemoteObservation {
        cursor: RemoteCursor {
            session_id: session.to_string(),
            sequence,
        },
        outcome: match outcome {
            SyncOutcome::Full => RemoteSyncOutcome::Full,
            SyncOutcome::Delta => RemoteSyncOutcome::Delta,
            SyncOutcome::Unchanged => RemoteSyncOutcome::Unchanged,
            _ => return Err(failed("unsupported synchronization outcome")),
        },
        observation,
    })
}

pub(crate) fn unexpected(response: Response) -> RemoteError {
    // Do not include terminal output or checkpoint bytes in error strings.
    let _ = response;
    failed("host returned an unexpected response type")
}

#[cfg(test)]
mod tests;
