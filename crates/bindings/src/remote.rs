//! Remote clients keep network futures and the native replica on one owned thread.
use crate::{InputDelivery, InputReceipt, Observation, owner::convert_observation};
use std::{
    future::Future,
    pin::Pin,
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use terminal_engine_remote::{
    Client, Cursor, EndpointAddr, EndpointId, InputStatus, Network, Replica, Request, Response,
    SecretKey, Uuid,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc as channel, oneshot};

type Result<T, E = RemoteError> = std::result::Result<T, E>;
type ReplicaOwner = Rc<AsyncMutex<Replica>>;
type Task = Pin<Box<dyn Future<Output = ()>>>;
type Job = Box<dyn FnOnce(Arc<Client>, ReplicaOwner) -> Task + Send>;

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum RemoteError {
    #[error("invalid remote configuration: {message}")]
    Invalid { message: String },
    #[error("remote operation failed: {message}")]
    Failed { message: String },
    /// Input might have reached the host. Query its UUID; do not send it again automatically.
    #[error("remote operation has an uncertain outcome: {message}")]
    Uncertain { message: String },
    #[error("remote client is closed")]
    Closed,
    #[error("remote client request queue is full")]
    Overloaded,
    #[error("remote watch timed out")]
    TimedOut,
}

fn failed(error: impl std::fmt::Display) -> RemoteError {
    RemoteError::Failed {
        message: error.to_string(),
    }
}

fn remote(error: terminal_engine_remote::Error) -> RemoteError {
    match error {
        terminal_engine_remote::Error::Uncertain(message) => RemoteError::Uncertain { message },
        error => failed(error),
    }
}

fn invalid(error: impl std::fmt::Display) -> RemoteError {
    RemoteError::Invalid {
        message: error.to_string(),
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

#[derive(uniffi::Record)]
pub struct RemoteObservation {
    pub cursor: RemoteCursor,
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
    jobs: channel::Sender<Job>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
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
        let (jobs, mut requests) = channel::channel::<Job>(64);
        let (stop, mut stopped) = oneshot::channel();
        let (ready, startup) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("terminal-remote-binding".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready.send(Err(failed(error)));
                        return;
                    }
                };
                let local = tokio::task::LocalSet::new();
                local.block_on(&runtime, async move {
                    let client = match Client::connect(network, address).await {
                        Ok(client) => Arc::new(client),
                        Err(error) => {
                            let _ = ready.send(Err(remote(error)));
                            return;
                        }
                    };
                    if ready.send(Ok(client.id().to_string())).is_err() {
                        client.close().await;
                        return;
                    }
                    let replica = Rc::new(AsyncMutex::new(Replica::new()));
                    let mut tasks = tokio::task::JoinSet::new();
                    loop {
                        tokio::select! {
                            biased;
                            _ = &mut stopped => break,
                            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
                            job = requests.recv(), if tasks.len() < 64 => {
                                let Some(job) = job else { break };
                                tasks.spawn_local(job(client.clone(), replica.clone()));
                            }
                        }
                    }
                    requests.close();
                    tasks.abort_all();
                    client.close().await;
                    while tasks.join_next().await.is_some() {}
                });
            })
            .map_err(failed)?;
        match startup.recv() {
            Ok(Ok(id)) => Ok(Arc::new(Self {
                id,
                jobs,
                stop: Mutex::new(Some(stop)),
                thread: Mutex::new(Some(thread)),
            })),
            result => {
                let _ = thread.join();
                match result {
                    Ok(Err(error)) => Err(error),
                    _ => Err(RemoteError::Closed),
                }
            }
        }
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
            let mut replica = replica.lock().await;
            match client
                .call(Request::Attach { session })
                .await
                .map_err(remote)?
            {
                Response::Attached(_) => {
                    *replica = Replica::new();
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
            let mut replica = replica.lock().await;
            synchronize(&client, &mut replica, false).await
        })
    }

    /// Wait without polling. The first call returns an initial observation immediately.
    /// Timeout cancels only this watch; shutdown also releases blocked callers.
    pub fn watch(&self, timeout_ms: u32) -> Result<RemoteObservation> {
        if timeout_ms == 0 {
            return Err(invalid("watch timeout must be greater than zero"));
        }
        self.run(move |client, replica| async move {
            tokio::time::timeout(Duration::from_millis(u64::from(timeout_ms)), async {
                let mut replica = replica.lock().await;
                synchronize(&client, &mut replica, true).await
            })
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
        let (reply, result) = mpsc::sync_channel(1);
        let job: Job = Box::new(move |client, replica| {
            Box::pin(async move {
                let result = operation(client, replica).await;
                let _ = reply.send(result);
            })
        });
        self.jobs.try_send(job).map_err(|error| match error {
            channel::error::TrySendError::Full(_) => RemoteError::Overloaded,
            channel::error::TrySendError::Closed(_) => RemoteError::Closed,
        })?;
        result.recv().map_err(|_| RemoteError::Closed)?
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
                Response::Input(InputStatus::Unknown) => Ok(RemoteInputStatus::Unknown),
                Response::Input(InputStatus::Accepted { receipt, delivery }) => {
                    Ok(RemoteInputStatus::Accepted {
                        receipt: Arc::new(InputReceipt { native: receipt }),
                        delivery,
                    })
                }
                response => Err(unexpected(response)),
            }
        })
    }

    fn close(&self) -> Result<()> {
        if let Some(stop) = self.stop.lock().map_err(failed)?.take() {
            let _ = stop.send(());
        }
        // Keep the join lock until shutdown completes, including concurrent callers.
        let mut thread = self.thread.lock().map_err(failed)?;
        if let Some(thread) = thread.take() {
            thread
                .join()
                .map_err(|_| failed("remote owner thread panicked"))?;
        }
        Ok(())
    }
}

impl Drop for RemoteClient {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

async fn synchronize(
    client: &Client,
    replica: &mut Replica,
    watch: bool,
) -> Result<RemoteObservation> {
    if watch {
        replica.watch(client).await.map_err(remote)?;
    } else {
        replica.sync(client).await.map_err(remote)?;
    }
    let Cursor { session, sequence } = replica
        .cursor()
        .ok_or_else(|| failed("missing remote cursor"))?;
    let native =
        terminal_engine::automation::Observation::capture(replica.session().map_err(remote)?)
            .map_err(failed)?;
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
        observation,
    })
}

fn unexpected(response: Response) -> RemoteError {
    // Do not include terminal output or checkpoint bytes in error strings.
    let _ = response;
    failed("host returned an unexpected response type")
}

#[cfg(test)]
mod tests;
