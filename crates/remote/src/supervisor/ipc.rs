use super::{Call, Command, Discovery, Status, invalid, storage};
use crate::{EndpointAddr, EndpointId, Error, Result, SecretKey, SessionId, Uuid};
use iroh::{
    Endpoint,
    endpoint::{Connection, NetReportConfig, PortmapperConfig, presets},
};
use irpc::{channel::oneshot, rpc::read_request, rpc_requests};
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::{Semaphore, mpsc},
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const ALPN: &[u8] = b"terminal-engine/supervisor/1";
const DEADLINE: Duration = Duration::from_secs(45);
const CONNECTIONS: usize = 16;
const MAX_STATUS: usize = 64 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct Request {
    instance: Uuid,
    command: Command,
}

#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    // Public status includes JSON-tagged lifetime policy. Keep it in the same
    // bounded JSON form as the CLI, rather than postcard's non-self-describing form.
    Status(Vec<u8>),
    Denied,
    Busy,
    Failure(String),
}

#[rpc_requests(message = Message)]
#[derive(Debug, Serialize, Deserialize)]
enum Protocol {
    #[rpc(tx = oneshot::Sender<Reply>)]
    Request(Request),
}

/// Authenticated controller of one supervisor instance. Dropping a client never
/// changes session lifetime. Only the pinned controller credential is admitted.
pub struct SupervisorClient {
    endpoint: Endpoint,
    discovery: Discovery,
}

impl SupervisorClient {
    /// Load private discovery and controller credentials created by `initialize`.
    pub async fn open(directory: &Path) -> Result<Self> {
        Self::connect(
            storage::discovery(directory)?,
            storage::key(directory, "controller.key")?,
        )
        .await
    }

    /// Connect to explicitly approved discovery with a controller secret key.
    /// The discovery address pins the service identity and process instance.
    pub async fn connect(discovery: Discovery, controller: SecretKey) -> Result<Self> {
        validate_address(&discovery.address)?;
        Ok(Self {
            endpoint: endpoint(controller).await?,
            discovery,
        })
    }

    pub async fn status(&self) -> Result<Status> {
        self.call(Command::Status).await
    }

    /// Explicitly authorize this current device loopback endpoint and selection.
    /// A lost device publication is never replayed. An identity mismatch or invalid
    /// selection leaves a current publication intact. A failed new registration
    /// after withdrawal leaves the host alive but unpublished.
    pub async fn republish(
        &self,
        device: EndpointAddr,
        sessions: Vec<SessionId>,
    ) -> Result<Status> {
        validate_address(&device)?;
        if sessions.is_empty() || sessions.len() > 256 {
            return Err(invalid("select 1 to 256 sessions"));
        }
        self.call(Command::Republish { device, sessions }).await
    }

    /// Release publication routes and writer leases, without stopping PTYs.
    pub async fn withdraw(&self) -> Result<Status> {
        self.call(Command::Withdraw).await
    }

    /// Request permanent stop of this instance. A successful reply acknowledges
    /// withdrawal; the service then drops its host and closes its endpoint.
    /// An uncertain result must not be replayed against a different instance.
    pub async fn stop(&self) -> Result<()> {
        self.call(Command::Stop).await.map(|_| ())
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }

    async fn call(&self, command: Command) -> Result<Status> {
        let request = Request {
            instance: self.discovery.instance,
            command,
        };
        let conn = timeout(
            DEADLINE,
            self.endpoint.connect(self.discovery.address.clone(), ALPN),
        )
        .await
        .map_err(disconnected)?
        .map_err(disconnected)?;
        let rpc = irpc::Client::<Protocol>::boxed(conn.clone());
        let result = timeout(DEADLINE, rpc.rpc(request)).await;
        conn.close(0u32.into(), b"complete");
        match result.map_err(uncertain)?.map_err(uncertain)? {
            Reply::Status(bytes) => {
                if bytes.len() > MAX_STATUS {
                    return Err(invalid("supervisor status exceeds limit"));
                }
                let status: Status =
                    serde_json::from_slice(&bytes).map_err(|error| invalid(&error.to_string()))?;
                if status.instance != self.discovery.instance
                    || status.publisher != self.discovery.publisher
                    || status.device != self.discovery.device
                    || status.local != self.discovery.local
                {
                    return Err(invalid("supervisor response identity mismatch"));
                }
                Ok(status)
            }
            Reply::Denied => Err(Error::Denied),
            Reply::Busy => Err(Error::Busy),
            Reply::Failure(message) => Err(Error::Remote(message)),
        }
    }
}

pub(super) fn validate_address(address: &EndpointAddr) -> Result<()> {
    if address.addrs.len() != 1 || !address.ip_addrs().any(|a| a.ip().is_loopback()) {
        return Err(Error::Denied);
    }
    Ok(())
}

pub(super) async fn endpoint(key: SecretKey) -> Result<Endpoint> {
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .map_err(|e| invalid(&e.to_string()))?
        .clear_relay_transports()
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal())
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .map_err(disconnected)
}

pub(super) async fn serve(
    endpoint: Endpoint,
    controller: EndpointId,
    instance: Uuid,
    calls: mpsc::Sender<Call>,
    stop: CancellationToken,
) {
    let admission = Arc::new(Semaphore::new(CONNECTIONS));
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break };
                let Ok(permit) = admission.clone().try_acquire_owned() else { incoming.refuse(); continue };
                let calls = calls.clone();
                let stop = stop.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    tokio::select! {
                        _ = stop.cancelled() => {},
                        _ = timeout(DEADLINE, async {
                            let Ok(conn) = incoming.await else { return };
                            if conn.remote_id() != controller { conn.close(0u32.into(), b"denied"); return; }
                            handle(conn, instance, &calls).await;
                        }) => {},
                    }
                });
            }
        }
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    stop.cancel();
}

async fn handle(conn: Connection, instance: Uuid, calls: &mpsc::Sender<Call>) {
    let Ok(Some(Message::Request(request))) = read_request::<Protocol>(&conn).await else {
        return;
    };
    if request.inner.instance != instance {
        send_reply(conn, request.tx, Reply::Denied).await;
        return;
    }
    let (reply, receive) = tokio::sync::oneshot::channel();
    let (acknowledge, acknowledged) = tokio::sync::oneshot::channel();
    let call = Call {
        command: request.inner.command,
        reply,
        acknowledged,
    };
    if calls.try_send(call).is_err() {
        send_reply(conn, request.tx, Reply::Busy).await;
        return;
    }
    let result = match receive.await {
        Ok(Ok(status)) => match serde_json::to_vec(&status) {
            Ok(bytes) if bytes.len() <= MAX_STATUS => Reply::Status(bytes),
            Ok(_) => Reply::Failure("supervisor status exceeds limit".into()),
            Err(error) => Reply::Failure(error.to_string()),
        },
        Ok(Err(Error::Denied)) => Reply::Denied,
        Ok(Err(Error::Busy)) => Reply::Busy,
        Ok(Err(error)) => Reply::Failure(error.to_string()),
        Err(_) => return,
    };
    send_reply(conn, request.tx, result).await;
    let _ = acknowledge.send(());
}

async fn send_reply(conn: Connection, reply: oneshot::Sender<Reply>, result: Reply) {
    if reply.send(result).await.is_ok() {
        // QUIC delivery may still be pending when send returns. Retain every
        // response, including denials, until the client consumes it and closes.
        let _ = timeout(Duration::from_secs(2), conn.closed()).await;
    }
}

fn disconnected(error: impl std::fmt::Display) -> Error {
    Error::Disconnected(error.to_string())
}
fn uncertain(error: impl std::fmt::Display) -> Error {
    Error::Uncertain(error.to_string())
}
