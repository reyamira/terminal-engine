use super::{Control, PAIR_ALPN, runtime::Runtime};
use crate::{EndpointAddr, EndpointId, Error, Request, Result, SecretKey, SessionId, read_key};
use iroh::{
    Endpoint,
    endpoint::{ConnectOptions, Connection, NetReportConfig, PortmapperConfig, presets},
};
use irpc::{
    channel::{mpsc, oneshot},
    rpc::read_request,
    rpc_requests,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

// Local apps can receive the same versioned continuations as remote clients.
const LOCAL: &[u8] = b"terminal-engine/control/2";
const TYPED_LOCAL: &[u8] = b"terminal-engine/control/2/errors/1";
const ENGINE_LOCAL: &[u8] = b"terminal-engine/control/2/errors/2";
const REMOTE_LOCAL: &[u8] = b"terminal-engine/control/2/errors/3";
// Typed input requires this extension before any new Request identifier is sent.
const INPUT_LOCAL: &[u8] = b"terminal-engine/control/2/input/1";
const IMAGES_LOCAL: &[u8] = b"terminal-engine/control/2/images/1";
const INPUT_IMAGES_LOCAL: &[u8] = b"terminal-engine/control/2/input/1/images/1";

pub(crate) fn provider_images(conn: &Connection) -> bool {
    conn.alpn() == INPUT_IMAGES_LOCAL
}

pub(super) fn engine_errors(conn: &Connection) -> bool {
    conn.alpn() == ENGINE_LOCAL || remote_errors(conn)
}

pub(super) fn remote_errors(conn: &Connection) -> bool {
    conn.alpn() == REMOTE_LOCAL || conn.alpn() == INPUT_LOCAL || provider_images(conn)
}

pub(crate) fn preflight_input(conn: &Connection, request: &Request) -> Result<()> {
    if matches!(
        request,
        Request::Paste { .. } | Request::Mouse { .. } | Request::Focus { .. }
    ) && conn.alpn() != INPUT_LOCAL
        && !provider_images(conn)
    {
        return Err(invalid(
            "local peer does not support typed input; upgrade the peer",
        ));
    }
    Ok(())
}
const DEADLINE: Duration = Duration::from_secs(15);
const PART: usize = 256 * 1024;
const MAX_REPLY: usize = crate::MAX_FRAME + PART;

#[cfg(test)]
mod tests;

// Each local call owns its connection. Dropping an idle watch must notify the
// daemon, not leave an abandoned subscription consuming data capacity.
struct LocalExchange(Connection);

impl Drop for LocalExchange {
    fn drop(&mut self) {
        self.0.close(0u32.into(), b"local request ended");
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Manage(Vec<u8>);
#[derive(Debug, Serialize, Deserialize)]
struct Terminal {
    host: EndpointId,
    session: Option<SessionId>,
    request: Request,
}

#[derive(Serialize, Deserialize)]
struct Images {
    host: EndpointId,
    session: SessionId,
    plan: crate::images::Plan,
}

#[derive(Debug, Serialize, Deserialize)]
struct Publish(Vec<SessionId>);
#[derive(Debug, Serialize, Deserialize)]
struct DeviceId;
// irpc frames are smaller than a full terminal checkpoint. An explicit final
// fragment distinguishes a complete reply from a cancelled stream.
#[derive(Debug, Serialize, Deserialize)]
enum Part {
    Data(Vec<u8>),
    End(Vec<u8>),
    Failure(String),
    Denied,
    Uncertain(String),
    Busy,
    // Appended tags are sent only after TYPED_LOCAL negotiation.
    Invalid(String),
    Disconnected(String),
    Io(String),
    // Appended only after ENGINE_LOCAL negotiation.
    Engine(crate::EngineFailure),
    // Appended only after REMOTE_LOCAL negotiation.
    Remote(crate::RemoteFailure),
}

impl Part {
    fn failure(error: Error, alpn: &[u8]) -> Self {
        let typed = alpn == TYPED_LOCAL
            || alpn == ENGINE_LOCAL
            || alpn == REMOTE_LOCAL
            || alpn == INPUT_LOCAL
            || alpn == INPUT_IMAGES_LOCAL;
        match error {
            Error::Denied => Self::Denied,
            Error::WriterOwned
                if alpn == REMOTE_LOCAL || alpn == INPUT_LOCAL || alpn == INPUT_IMAGES_LOCAL =>
            {
                Self::Remote(Error::WriterOwned.into())
            }
            Error::WriterOwned => Self::Busy,
            Error::Busy => Self::Busy,
            Error::Uncertain(message) => Self::Uncertain(message),
            Error::Invalid(message) if typed => Self::Invalid(message),
            Error::Disconnected(message) if typed => Self::Disconnected(message),
            Error::Io(error) if typed => Self::Io(error.to_string()),
            Error::Engine(error)
                if alpn == ENGINE_LOCAL
                    || alpn == REMOTE_LOCAL
                    || alpn == INPUT_LOCAL
                    || alpn == INPUT_IMAGES_LOCAL =>
            {
                Self::Engine(error.into())
            }
            Error::Persistence(error)
                if alpn == REMOTE_LOCAL || alpn == INPUT_LOCAL || alpn == INPUT_IMAGES_LOCAL =>
            {
                Self::Remote(Error::Persistence(error).into())
            }
            // Legacy clients keep their original Failure text. Remote strings
            // are never parsed as typed errors, even on the new protocol.
            other => Self::Failure(other.to_string()),
        }
    }
}

#[rpc_requests(message=LocalMessage)]
#[derive(Debug, Serialize, Deserialize)]
enum LocalProtocol {
    #[rpc(tx=mpsc::Sender<Part>)]
    Manage(Manage),
    #[rpc(tx=mpsc::Sender<Part>)]
    Terminal(Terminal),
    #[rpc(tx=oneshot::Sender<bool>)]
    Publish(Publish),
    #[rpc(tx=oneshot::Sender<Option<EndpointId>>)]
    DeviceId(DeviceId),
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Enrollment {
    Ticket(String),
    Tailnet,
    RequestGuestControl,
    GuestTicket(String),
}
#[cfg(feature = "directory")]
use super::directory::{Query, Reply, Wait, Wake};

#[rpc_requests(message=PairMessage)]
#[derive(Debug, Serialize, Deserialize)]
enum PairProtocol {
    #[rpc(tx=oneshot::Sender<Option<bool>>)]
    Enroll(Enrollment),
    #[cfg(feature = "directory")]
    #[rpc(tx=oneshot::Sender<Option<Reply>>)]
    Directory(Query),
    #[cfg(feature = "directory")]
    #[rpc(tx=mpsc::Sender<Wake>)]
    WatchDirectory(Wait),
}

fn lost(e: impl std::fmt::Display) -> Error {
    Error::Disconnected(e.to_string())
}
fn invalid(e: impl std::fmt::Display) -> Error {
    Error::Invalid(e.to_string())
}

pub(super) async fn loopback(key: SecretKey) -> Result<Endpoint> {
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .map_err(invalid)?
        .clear_relay_transports()
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal())
        .alpns(vec![
            IMAGES_LOCAL.to_vec(),
            INPUT_IMAGES_LOCAL.to_vec(),
            INPUT_LOCAL.to_vec(),
            REMOTE_LOCAL.to_vec(),
            ENGINE_LOCAL.to_vec(),
            TYPED_LOCAL.to_vec(),
            LOCAL.to_vec(),
        ])
        .bind()
        .await
        .map_err(lost)
}

/// Authenticated application connection. Only the approved application key is needed.
pub struct DeviceClient {
    endpoint: Endpoint,
    addr: std::sync::RwLock<EndpointAddr>,
    dial_timeout: Duration,
}
impl DeviceClient {
    pub async fn new(addr: EndpointAddr, key: SecretKey) -> Result<Self> {
        Self::with_dial_timeout(addr, key, DEADLINE).await
    }

    pub(crate) async fn with_dial_timeout(
        addr: EndpointAddr,
        key: SecretKey,
        dial_timeout: Duration,
    ) -> Result<Self> {
        Self::validate_local_addr(&addr)?;
        Ok(Self {
            endpoint: loopback(key).await?,
            addr: std::sync::RwLock::new(addr),
            dial_timeout,
        })
    }

    fn validate_local_addr(addr: &EndpointAddr) -> Result<()> {
        if addr.addrs.len() != 1 || !addr.ip_addrs().any(|a| a.ip().is_loopback()) {
            return Err(Error::Denied);
        }
        Ok(())
    }

    /// Explicitly trust a replacement local daemon endpoint after its restart.
    /// Obtain this address from the owner's private control file or authenticated IPC.
    /// Existing calls retain their pinned endpoint. This never replays a call.
    pub fn replace_local_addr(&self, addr: EndpointAddr) -> Result<()> {
        Self::validate_local_addr(&addr)?;
        *self.addr.write().unwrap() = addr;
        Ok(())
    }

    fn local_addr(&self) -> EndpointAddr {
        self.addr.read().unwrap().clone()
    }
    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }
    pub async fn close(&self) {
        self.endpoint.close().await;
    }

    /// Read the daemon's public identity through the pinned local endpoint.
    /// Requires an approved application, publisher, or the owner key.
    pub async fn device_id(&self) -> Result<EndpointId> {
        let conn = timeout(
            self.dial_timeout,
            self.endpoint.connect(self.local_addr(), LOCAL),
        )
        .await
        .map_err(lost)?
        .map_err(lost)?;
        let rpc = irpc::Client::<LocalProtocol>::boxed(conn.clone());
        let result = timeout(DEADLINE, rpc.rpc(DeviceId)).await;
        conn.close(0u32.into(), b"complete");
        result.map_err(lost)?.map_err(lost)?.ok_or(Error::Denied)
    }

    pub(super) async fn register(&self, sessions: Vec<SessionId>) -> Result<Connection> {
        let conn = self.connect_local().await?;
        let rpc = irpc::Client::<LocalProtocol>::boxed(conn.clone());
        if !timeout(DEADLINE, rpc.rpc(Publish(sessions)))
            .await
            .map_err(lost)?
            .map_err(lost)?
        {
            conn.close(0u32.into(), b"denied");
            return Err(Error::Denied);
        }
        Ok(conn)
    }

    async fn connect_local(&self) -> Result<Connection> {
        let options = ConnectOptions::new().with_additional_alpns(vec![
            INPUT_LOCAL.to_vec(),
            REMOTE_LOCAL.to_vec(),
            ENGINE_LOCAL.to_vec(),
            TYPED_LOCAL.to_vec(),
            LOCAL.to_vec(),
        ]);
        timeout(self.dial_timeout, async {
            self.endpoint
                .connect_with_opts(self.local_addr(), INPUT_IMAGES_LOCAL, options)
                .await
                .map_err(lost)?
                .await
                .map_err(lost)
        })
        .await
        .map_err(lost)?
    }

    pub(crate) async fn images(
        &self,
        host: EndpointId,
        session: SessionId,
        plan: crate::images::Plan,
        cache: &mut crate::images::Cache,
    ) -> Result<Vec<crate::images::Record>> {
        plan.validate()?;
        if plan.since.session != session || plan.next.session != session {
            return Err(invalid("image cursor belongs to another session"));
        }
        let options = ConnectOptions::new().with_additional_alpns(vec![
            INPUT_IMAGES_LOCAL.to_vec(),
            INPUT_LOCAL.to_vec(),
            REMOTE_LOCAL.to_vec(),
            ENGINE_LOCAL.to_vec(),
            TYPED_LOCAL.to_vec(),
            LOCAL.to_vec(),
        ]);
        let conn = timeout(self.dial_timeout, async {
            self.endpoint
                .connect_with_opts(self.local_addr(), IMAGES_LOCAL, options)
                .await
                .map_err(lost)?
                .await
                .map_err(lost)
        })
        .await
        .map_err(lost)??;
        let _exchange = LocalExchange(conn.clone());
        if conn.alpn() != IMAGES_LOCAL {
            return Ok(Vec::new());
        }
        timeout(Duration::from_secs(45), async {
            let mut wire = crate::network::open(&conn).await?;
            crate::network::send(
                &mut wire,
                &Images {
                    host,
                    session,
                    plan,
                },
            )
            .await?;
            let response = crate::network::receive(&mut wire).await?;
            match response {
                crate::Response::Ok => {}
                crate::Response::EngineFailure(failure) => return Err(failure.into_error()),
                crate::Response::RemoteFailure(failure) => return Err(failure.into_error()),
                crate::Response::Failure(message) => return Err(Error::Remote(message)),
                _ => return Err(invalid("unexpected image response")),
            }
            let batch = crate::images::receive_batch(&mut wire, cache).await?;
            cache.insert_batch(&batch)?;
            Ok(batch.records)
        })
        .await
        .map_err(lost)?
    }

    /// Calls are never replayed. A watch may remain pending until a change or revocation.
    pub async fn call(&self, command: Control) -> Result<Value> {
        self.request(command).await
    }

    pub(super) async fn request<T: serde::de::DeserializeOwned>(
        &self,
        command: Control,
    ) -> Result<T> {
        self.request_with_deadline(command, Duration::from_secs(45))
            .await
    }

    async fn request_with_deadline<T: serde::de::DeserializeOwned>(
        &self,
        command: Control,
        reply_deadline: Duration,
    ) -> Result<T> {
        let conn = self.connect_local().await?;
        let _exchange = LocalExchange(conn.clone());
        if let Control::Remote { request, .. } = &command {
            preflight_input(&conn, request)?;
        }
        let rpc = irpc::Client::<LocalProtocol>::boxed(conn);
        let watch = match &command {
            Control::WatchDeviceReport { .. } => true,
            Control::Remote { request, .. } => request.is_subscription(),
            #[cfg(feature = "directory")]
            Control::WatchDirectory { .. } => true,
            _ => false,
        };
        let safe = match &command {
            Control::Remote { request, .. } => request.is_safe_read(),
            Control::Status
            | Control::DeviceReport
            | Control::WatchDeviceReport { .. }
            | Control::Sessions
            | Control::Sharing { .. }
            | Control::Hosts
            | Control::Discover
            | Control::Tailnet => true,
            #[cfg(feature = "directory")]
            Control::Directory { .. }
            | Control::WatchDirectory { .. }
            | Control::CachedDirectory { .. } => true,
            _ => false,
        };
        let exchange = async {
            let mut parts = timeout(DEADLINE, async {
                match command {
                    Control::Remote {
                        host,
                        session,
                        request,
                    } => {
                        rpc.server_streaming(
                            Terminal {
                                host,
                                session,
                                request,
                            },
                            2,
                        )
                        .await
                    }
                    other => {
                        rpc.server_streaming(
                            Manage(serde_json::to_vec(&other).map_err(invalid)?),
                            2,
                        )
                        .await
                    }
                }
                .map_err(lost)
            })
            .await
            .map_err(lost)??;
            let mut bytes = Vec::new();
            loop {
                let part = parts
                    .recv()
                    .await
                    .map_err(lost)?
                    .ok_or_else(|| lost("incomplete device response"))?;
                let last = matches!(part, Part::End(_));
                let data = match part {
                    Part::Failure(e) => return Err(Error::Remote(e)),
                    Part::Invalid(e) => return Err(Error::Invalid(e)),
                    Part::Disconnected(e) => return Err(Error::Disconnected(e)),
                    Part::Io(e) => return Err(Error::Io(std::io::Error::other(e))),
                    Part::Denied => return Err(Error::Denied),
                    Part::Busy => return Err(Error::Busy),
                    Part::Uncertain(e) => return Err(Error::Uncertain(e)),
                    Part::Engine(failure) => return Err(failure.into_error()),
                    Part::Remote(failure) => return Err(failure.into_error()),
                    Part::Data(data) | Part::End(data) => data,
                };
                if bytes.len() + data.len() > MAX_REPLY {
                    return Err(crate::validation::invalid_response(
                        safe,
                        invalid("device response exceeds limit"),
                    ));
                }
                if last && bytes.is_empty() {
                    return serde_json::from_slice(&data).map_err(|error| {
                        crate::validation::invalid_response(safe, invalid(error))
                    });
                }
                bytes.extend_from_slice(&data);
                if last {
                    return serde_json::from_slice(&bytes).map_err(|error| {
                        crate::validation::invalid_response(safe, invalid(error))
                    });
                }
            }
        };
        let result = if watch {
            exchange.await
        } else {
            timeout(reply_deadline, exchange)
                .await
                .map_err(lost)
                .and_then(|r| r)
        };
        match result {
            Err(Error::Disconnected(message)) if !safe => Err(Error::Uncertain(message)),
            other => other,
        }
    }
}

/// Local owner helper. Other applications use DeviceClient, not owner.key.
pub async fn control(dir: &Path, cmd: Control) -> Result<Value> {
    let addr =
        serde_json::from_slice(&std::fs::read(dir.join("control.json"))?).map_err(invalid)?;
    let api = DeviceClient::new(addr, read_key(&dir.join("owner.key"))?).await?;
    let result = api.call(cmd).await;
    api.close().await;
    result
}

pub(super) async fn local(
    service: &Runtime,
    conn: Connection,
    mut admission: OwnedSemaphorePermit,
    data: &std::sync::Arc<Semaphore>,
) {
    let peer = conn.remote_id();
    if conn.alpn() == IMAGES_LOCAL {
        if peer == service.owner {
            let Ok(permit) = data.clone().try_acquire_owned() else {
                return;
            };
            admission = permit;
        }
        let transfer = async {
            let mut wire = crate::network::accept_stream(&conn).await?;
            let request: Images = timeout(DEADLINE, crate::network::receive(&mut wire))
                .await
                .map_err(lost)??;
            let result = service
                .images(
                    &conn,
                    request.host,
                    request.session,
                    request.plan,
                    &mut wire,
                )
                .await;
            if let Err(error) = result {
                crate::server::reply(&mut wire, Err(error), true, true, DEADLINE).await?;
            }
            let _ = timeout(DEADLINE, conn.closed()).await;
            Ok::<_, Error>(())
        };
        tokio::select! {
            biased;
            _ = service.stop.cancelled() => {}
            _ = conn.closed() => {}
            _ = timeout(Duration::from_secs(45), transfer) => {}
        }
        drop(admission);
        return;
    }
    let Ok(Ok(Some(message))) = timeout(DEADLINE, read_request::<LocalProtocol>(&conn)).await
    else {
        return;
    };
    let (tx, cmd) = match message {
        LocalMessage::DeviceId(msg) => {
            let allowed = peer == service.owner
                || service.registry.publisher_grant(peer).is_ok()
                || service
                    .registry
                    .snapshot()
                    .apps
                    .get(&peer)
                    .is_some_and(|app| app.grant.valid());
            let _ = timeout(
                DEADLINE,
                msg.tx.send(allowed.then(|| service.endpoint.id())),
            )
            .await;
            let _ = timeout(DEADLINE, conn.closed()).await;
            return;
        }
        LocalMessage::Publish(msg) => {
            let registration = tokio::select! {
                _ = service.stop.cancelled() => return,
                _ = conn.closed() => return,
                result = service.register(&conn, msg.inner.0) => result,
            };
            let sent = timeout(DEADLINE, msg.tx.send(registration.is_ok())).await;
            if let Ok((provider, membership)) = registration {
                if matches!(sent, Ok(Ok(()))) {
                    service
                        .server
                        .serve_provider(&provider, membership, &service.stop)
                        .await;
                }
                service.server.unregister(&provider);
            } else {
                let _ = timeout(DEADLINE, conn.closed()).await;
            }
            return;
        }
        LocalMessage::Manage(msg) => (
            msg.tx,
            serde_json::from_slice::<Control>(&msg.inner.0).map_err(invalid),
        ),
        LocalMessage::Terminal(msg) => {
            let Terminal {
                host,
                session,
                request,
            } = msg.inner;
            (
                msg.tx,
                Ok(Control::Remote {
                    host,
                    session,
                    request,
                }),
            )
        }
    };
    // An owner can also act as a terminal client. In particular a `Watch`
    // must not consume the capacity reserved for administration.
    let cmd = match cmd {
        Ok(command) if peer == service.owner && command.uses_data_capacity() => data
            .clone()
            .try_acquire_owned()
            .map(|permit| {
                admission = permit;
                command
            })
            .map_err(|_| Error::Busy),
        other => other,
    };
    let result = match cmd {
        Ok(command) if command.uses_data_capacity() => tokio::select! {
            biased;
            _=service.stop.cancelled()=>return,
            _=conn.closed()=>return,
            _=tx.closed()=>return,
            result=service.execute(peer,command,provider_images(&conn))=>result,
        },
        Ok(command) => service.execute(peer, command, provider_images(&conn)).await,
        Err(error) => Err(error),
    };
    let send = async {
        let last = match result {
            Ok(bytes) if bytes.len() <= PART => Part::End(bytes),
            Ok(bytes) if bytes.len() <= MAX_REPLY => {
                let mut chunks = bytes.chunks_exact(PART);
                for chunk in &mut chunks {
                    if tx.send(Part::Data(chunk.to_vec())).await.is_err() {
                        return;
                    }
                }
                Part::End(chunks.remainder().to_vec())
            }
            Ok(_) => Part::failure(invalid("reply exceeds device limit"), conn.alpn()),
            Err(error) => Part::failure(error, conn.alpn()),
        };
        let _ = tx.send(last).await;
        drop(tx);
        conn.closed().await;
    };
    let _ = timeout(DEADLINE, send).await;
    drop(admission);
}

pub(super) async fn enroll(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    request: Enrollment,
) -> Result<bool> {
    let conn = timeout(DEADLINE, endpoint.connect(addr, PAIR_ALPN))
        .await
        .map_err(lost)?
        .map_err(lost)?;
    let rpc = irpc::Client::<PairProtocol>::boxed(conn.clone());
    let reply = timeout(DEADLINE, rpc.rpc(request)).await;
    conn.close(0u32.into(), b"done");
    reply
        .map_err(|e| Error::Uncertain(e.to_string()))?
        .map_err(|e| Error::Uncertain(e.to_string()))?
        .ok_or(Error::Denied)
}

#[cfg(feature = "directory")]
pub(super) async fn directory(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    query: Query,
) -> Result<Option<Reply>> {
    timeout(DEADLINE, async {
        let conn = endpoint.connect(addr, PAIR_ALPN).await.map_err(lost)?;
        let rpc = irpc::Client::<PairProtocol>::boxed(conn.clone());
        let result = rpc.rpc(query).await.map_err(lost);
        conn.close(0u32.into(), b"done");
        result
    })
    .await
    .map_err(lost)?
}

#[cfg(feature = "directory")]
pub(super) async fn wait_directory(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    wait: Wait,
) -> Result<()> {
    let (conn, mut messages) = timeout(DEADLINE, async {
        let conn = endpoint.connect(addr, PAIR_ALPN).await.map_err(lost)?;
        let rpc = irpc::Client::<PairProtocol>::boxed(conn.clone());
        let messages = rpc.server_streaming(wait, 1).await.map_err(lost)?;
        Ok::<_, Error>((conn, messages))
    })
    .await
    .map_err(lost)??;
    let result = messages.recv().await;
    conn.close(0u32.into(), b"done");
    match result.map_err(lost)? {
        Some(Wake::Refresh) => Ok(()),
        Some(Wake::Busy) => Err(Error::Busy),
        None => Err(lost("directory watch closed")),
    }
}

pub(super) async fn incoming(service: &Runtime, conn: Connection, admission: OwnedSemaphorePermit) {
    let Ok(Ok(Some(message))) = timeout(DEADLINE, read_request::<PairProtocol>(&conn)).await else {
        return;
    };
    match message {
        PairMessage::Enroll(msg) => {
            let result = service.admit(&conn, msg.inner).await;
            let _ = timeout(DEADLINE, msg.tx.send(result.ok())).await;
        }
        #[cfg(feature = "directory")]
        PairMessage::Directory(msg) => {
            let reply = service.directory_reply(conn.remote_id(), msg.inner).await;
            let _ = timeout(DEADLINE, msg.tx.send(reply.ok())).await;
        }
        #[cfg(feature = "directory")]
        PairMessage::WatchDirectory(msg) => {
            // Retain a separate, bounded permit for the entire idle connection.
            // An idle subscription never occupies an enrollment slot.
            let Ok(_watch) = service.directory_watches.try_acquire() else {
                let _ = timeout(DEADLINE, msg.tx.send(Wake::Busy)).await;
                drop(msg.tx);
                let _ = timeout(DEADLINE, conn.closed()).await;
                return;
            };
            drop(admission);
            let wake = tokio::select! {
                biased;
                _ = service.stop.cancelled() => return,
                _ = conn.closed() => return,
                _ = msg.tx.closed() => return,
                result = service.directory_changed(conn.remote_id(), msg.inner) => match result {
                    Err(Error::Busy) => Wake::Busy,
                    _ => Wake::Refresh,
                },
            };
            let _ = timeout(DEADLINE, msg.tx.send(wake)).await;
            drop(msg.tx);
            tokio::select! {
                _ = service.stop.cancelled() => {},
                _ = timeout(DEADLINE, conn.closed()) => {},
            }
            return;
        }
    }
    let _ = timeout(DEADLINE, conn.closed()).await;
    drop(admission);
}
