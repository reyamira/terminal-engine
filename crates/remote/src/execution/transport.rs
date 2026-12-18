use super::*;
use crate::network;
use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{ConnectOptions, Connection},
};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Submit(Command),
    Status {
        id: Uuid,
    },
    Result {
        id: Uuid,
    },
    Cancel {
        id: Uuid,
    },
    Wait {
        id: Uuid,
        timeout_ms: u64,
    },
    History {
        before_sequence: Option<u64>,
        limit: usize,
    },
    Artifact {
        id: Uuid,
        name: String,
        offset: u64,
    },
    ArtifactManifest {
        id: Uuid,
        name: String,
    },
    Environment,
    LastSequence,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Task(Task),
    Result(Option<TaskResult>),
    History(Vec<Task>),
    Artifact(ArtifactRange),
    ArtifactManifest(ArtifactManifest),
    Environment(Environment),
    LastSequence(u64),
    Error(Fault),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Fault {
    Denied,
    Busy,
    Invalid(String),
    Failed(String),
}

impl Fault {
    fn from_error(error: Error) -> Self {
        match error {
            Error::Denied => Self::Denied,
            Error::Busy => Self::Busy,
            Error::Invalid(message) => Self::Invalid(message),
            error => Self::Failed(error.to_string()),
        }
    }
    fn into_error(self) -> Error {
        match self {
            Self::Denied => Error::Denied,
            Self::Busy => Error::Busy,
            Self::Invalid(message) => invalid(message),
            Self::Failed(message) => Error::Remote(message),
        }
    }
}

/// A peer-authenticated connection. Clones share it; dropping a client does not
/// cancel accepted tasks. Use `cancel` for a task, or `close` for this connection.
#[derive(Clone)]
pub struct Client {
    connection: Connection,
    config: TransportConfig,
}

impl Client {
    /// The endpoint must come from explicit `Network::bind_execution` opt-in.
    /// Address identities are verified by Iroh's authenticated handshake.
    pub async fn connect(endpoint: &Endpoint, address: EndpointAddr) -> Result<Self> {
        Self::connect_with_config(endpoint, address, TransportConfig::default()).await
    }

    pub async fn connect_with_config(
        endpoint: &Endpoint,
        address: EndpointAddr,
        config: TransportConfig,
    ) -> Result<Self> {
        config.validate()?;
        if address.is_empty() {
            return Err(invalid("execution requires an explicit peer address"));
        }
        let connection = tokio::time::timeout(config.handshake_timeout, async {
            let connecting = endpoint
                .connect_with_opts(address, ALPN, ConnectOptions::new())
                .await
                .map_err(disconnected)?;
            connecting.await.map_err(disconnected)
        })
        .await
        .map_err(|_| disconnected("execution handshake deadline"))??;
        Ok(Self { connection, config })
    }

    pub fn transport_config(&self) -> &TransportConfig {
        &self.config
    }

    pub fn peer(&self) -> EndpointId {
        self.connection.remote_id()
    }
    pub fn close(&self) {
        self.connection
            .close(0u32.into(), b"execution client closed");
    }

    async fn call(&self, request: Request, timeout: Duration) -> Result<Reply> {
        let reply = tokio::time::timeout(timeout, async {
            let mut wire = network::open(&self.connection).await?;
            network::send(&mut wire, &request).await?;
            network::receive(&mut wire).await
        })
        .await
        .map_err(|_| disconnected("execution exchange deadline"))??;
        match reply {
            Reply::Error(error) => Err(error.into_error()),
            reply => Ok(reply),
        }
    }

    pub async fn submit(&self, command: Command) -> Result<Task> {
        let id = command.id;
        match self
            .call(Request::Submit(command), self.config.exchange_timeout)
            .await
        {
            Ok(Reply::Task(task)) => Ok(task),
            Ok(_) => Err(invalid("unexpected execution reply")),
            Err(Error::Disconnected(message)) => Err(Error::Uncertain(format!(
                "task {id}: {message}; query its status"
            ))),
            Err(error) => Err(error),
        }
    }
    pub async fn status(&self, id: Uuid) -> Result<Task> {
        match self
            .call(Request::Status { id }, self.config.exchange_timeout)
            .await?
        {
            Reply::Task(task) => Ok(task),
            _ => Err(invalid("unexpected execution reply")),
        }
    }
    pub async fn result(&self, id: Uuid) -> Result<Option<TaskResult>> {
        match self
            .call(Request::Result { id }, self.config.exchange_timeout)
            .await?
        {
            Reply::Result(result) => Ok(result),
            _ => Err(invalid("unexpected execution reply")),
        }
    }
    pub async fn cancel(&self, id: Uuid) -> Result<Task> {
        match self
            .call(Request::Cancel { id }, self.config.exchange_timeout)
            .await?
        {
            Reply::Task(task) => Ok(task),
            _ => Err(invalid("unexpected execution reply")),
        }
    }
    pub async fn wait(&self, id: Uuid, timeout: Duration) -> Result<Task> {
        if timeout > self.config.wait_timeout {
            return Err(invalid("execution wait exceeds the client deadline"));
        }
        match self
            .call(
                Request::Wait {
                    id,
                    timeout_ms: timeout.as_millis() as u64,
                },
                timeout
                    .checked_add(self.config.exchange_timeout)
                    .ok_or_else(|| invalid("execution wait deadline cannot be represented"))?,
            )
            .await?
        {
            Reply::Task(task) => Ok(task),
            _ => Err(invalid("unexpected execution reply")),
        }
    }
    pub async fn history(&self, before_sequence: Option<u64>, limit: usize) -> Result<Vec<Task>> {
        match self
            .call(
                Request::History {
                    before_sequence,
                    limit,
                },
                self.config.exchange_timeout,
            )
            .await?
        {
            Reply::History(tasks) => Ok(tasks),
            _ => Err(invalid("unexpected execution reply")),
        }
    }
    pub async fn artifact(
        &self,
        id: Uuid,
        name: impl Into<String>,
        offset: u64,
    ) -> Result<ArtifactRange> {
        match self
            .call(
                Request::Artifact {
                    id,
                    name: name.into(),
                    offset,
                },
                self.config.exchange_timeout,
            )
            .await?
        {
            Reply::Artifact(range) => Ok(range),
            _ => Err(invalid("unexpected execution reply")),
        }
    }
    /// Obtain a task-bound, immutable range manifest under the current grant.
    pub async fn artifact_manifest(
        &self,
        id: Uuid,
        name: impl Into<String>,
    ) -> Result<ArtifactManifest> {
        let name = name.into();
        match self
            .call(
                Request::ArtifactManifest {
                    id,
                    name: name.clone(),
                },
                self.config.exchange_timeout,
            )
            .await?
        {
            Reply::ArtifactManifest(manifest) => {
                manifest.validate()?;
                if manifest.task != id || manifest.artifact.name != name {
                    return Err(invalid("execution artifact manifest identity mismatch"));
                }
                Ok(manifest)
            }
            _ => Err(invalid("unexpected execution reply")),
        }
    }
    pub async fn environment(&self) -> Result<Environment> {
        match self
            .call(Request::Environment, self.config.exchange_timeout)
            .await?
        {
            Reply::Environment(environment) => Ok(environment),
            _ => Err(invalid("unexpected execution reply")),
        }
    }
    pub async fn last_sequence(&self) -> Result<u64> {
        match self
            .call(Request::LastSequence, self.config.exchange_timeout)
            .await?
        {
            Reply::LastSequence(sequence) => Ok(sequence),
            _ => Err(invalid("unexpected execution reply")),
        }
    }
}

struct Serving<'a>(&'a std::sync::atomic::AtomicBool);
impl Drop for Serving<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}
struct Connected(Connection);
impl Drop for Connected {
    fn drop(&mut self) {
        self.0
            .close(0u32.into(), b"execution service connection closed");
    }
}

impl Service {
    /// Serve one dedicated execution endpoint. Stopping this listener closes its
    /// clients, but accepted background tasks remain owned by the supervisor.
    /// The caller retains ownership of the endpoint and must close it separately.
    pub async fn serve(&self, endpoint: &Endpoint, stop: CancellationToken) -> Result<()> {
        if self
            .shared
            .serving
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(Error::Busy);
        }
        let _serving = Serving(&self.shared.serving);
        let stop = stop.child_token();
        let _stop = stop.clone().drop_guard();
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = self.shared.stop.cancelled() => break,
                Some(_) = clients.join_next(), if !clients.is_empty() => (),
                incoming = endpoint.accept() => {
                    let Some(incoming) = incoming else { break; };
                    if clients.len() >= self.shared.policy.limits.connections { incoming.refuse(); continue; }
                    let service = self.clone();
                    let stop = stop.clone();
                    clients.spawn(async move {
                        let connected = tokio::select! {
                            _ = stop.cancelled() => return,
                            _ = service.shared.stop.cancelled() => return,
                            connected = tokio::time::timeout(service.shared.policy.transport.handshake_timeout, incoming) => connected,
                        };
                        let Ok(Ok(connection)) = connected else { return; };
                        let connection = Connected(connection);
                        if connection.0.alpn() != ALPN { return; }
                        let peer = connection.0.remote_id();
                        let Ok((end, expires)) = service.connection_grant(peer) else { return; };
                        let expiry = async {
                            if let Some(expiry) = expires.and_then(|ms| tokio::time::Instant::now()
                                .checked_add(Duration::from_millis(ms.saturating_sub(now_ms())))) {
                                tokio::time::sleep_until(expiry).await;
                            } else { std::future::pending::<()>().await; }
                        };
                        tokio::select! {
                            biased;
                            _ = stop.cancelled() => (),
                            _ = service.shared.stop.cancelled() => (),
                            _ = end.cancelled() => (),
                            _ = expiry => (),
                            _ = connection.0.closed() => (),
                            _ = service.requests(&connection.0, peer) => (),
                        }
                    });
                }
            }
        }
        stop.cancel();
        while clients.join_next().await.is_some() {}
        Ok(())
    }

    async fn requests(&self, connection: &Connection, peer: EndpointId) {
        self.requests_observed(
            connection,
            peer,
            #[cfg(test)]
            None,
        )
        .await;
    }

    async fn requests_observed(
        &self,
        connection: &Connection,
        peer: EndpointId,
        #[cfg(test)] waits: Option<tokio::sync::mpsc::Sender<Uuid>>,
    ) {
        let mut requests = JoinSet::new();
        loop {
            tokio::select! {
                Some(_) = requests.join_next(), if !requests.is_empty() => (),
                stream = network::accept_stream_with_limit(connection, REQUEST_FRAME), if requests.len() < self.shared.policy.limits.streams_per_connection => {
                    let Ok(mut wire) = stream else { return; };
                    let service = self.clone();
                    #[cfg(test)]
                    let waits = waits.clone();
                    requests.spawn(async move {
                        let exchange = service.shared.policy.transport.exchange_timeout;
                        let request = tokio::time::timeout(exchange, network::receive::<Request>(&mut wire)).await;
                        let Ok(Ok(request)) = request else { return; };
                        #[cfg(test)]
                        if let Request::Wait { id, .. } = &request {
                            if let Some(waits) = waits {
                                let _ = waits.try_send(*id);
                            }
                        }
                        let result = match &request {
                            Request::Wait { .. } => tokio::select! {
                                biased;
                                _ = wire.cancelled() => return,
                                result = service.dispatch(peer, request) => result,
                            },
                            _ => service.dispatch(peer, request).await,
                        };
                        let reply = match result {
                            Ok(reply) => reply,
                            Err(error) => Reply::Error(Fault::from_error(error)),
                        };
                        let _ = tokio::time::timeout(exchange, network::send(&mut wire, &reply)).await;
                    });
                }
            }
        }
    }

    async fn dispatch(&self, peer: EndpointId, request: Request) -> Result<Reply> {
        self.authorized(peer)?;
        Ok(match request {
            Request::Submit(command) => Reply::Task(self.submit(peer, command)?),
            Request::Status { id } => Reply::Task(self.status(peer, id)?),
            Request::Result { id } => Reply::Result(self.result(peer, id)?),
            Request::Cancel { id } => Reply::Task(self.cancel(peer, id)?),
            Request::Wait { id, timeout_ms } => Reply::Task(
                self.wait(peer, id, Duration::from_millis(timeout_ms))
                    .await?,
            ),
            Request::History {
                before_sequence,
                limit,
            } => Reply::History(self.history(peer, before_sequence, limit)?),
            Request::Artifact { id, name, offset } => {
                Reply::Artifact(self.artifact(peer, id, &name, offset)?)
            }
            Request::ArtifactManifest { id, name } => {
                Reply::ArtifactManifest(self.artifact_manifest(peer, id, &name)?)
            }
            Request::Environment => Reply::Environment(self.environment(peer)?),
            Request::LastSequence => Reply::LastSequence(self.last_sequence(peer)?),
        })
    }
}

#[cfg(all(test, unix))]
pub(super) mod testing;

fn disconnected(error: impl std::fmt::Display) -> Error {
    Error::Disconnected(error.to_string())
}
