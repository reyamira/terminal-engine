use super::*;
use crate::Network;
use std::{
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::mpsc;

pub(in crate::execution) struct Peer {
    pub server: Server,
    pub host: Endpoint,
    pub device: Endpoint,
    pub client: Client,
    pub submissions: mpsc::Receiver<Uuid>,
    pub waits: mpsc::Receiver<Uuid>,
    /// 0: normal; 1: interrupt after a range; 2: corrupt range; 3: lose submit reply.
    pub behavior: Arc<AtomicUsize>,
    stop: CancellationToken,
    listener: tokio::task::JoinHandle<()>,
}

pub(in crate::execution) fn operation(script: &str) -> Operation {
    let mut operation = Operation::new("/bin/sh", "/tmp");
    operation.arguments = vec![
        Argument::Literal("-c".into()),
        Argument::Literal(script.into()),
    ];
    operation.timeout = Duration::from_secs(3);
    operation
}

impl Peer {
    pub async fn start(operations: &[(&str, Operation)]) -> Self {
        Self::start_inner(operations, None).await
    }

    pub async fn start_bounded(operations: &[(&str, Operation)], streams: usize) -> Self {
        Self::start_inner(operations, Some(streams)).await
    }

    async fn start_inner(operations: &[(&str, Operation)], streams: Option<usize>) -> Self {
        let policy = Policy {
            operations: operations
                .iter()
                .map(|(name, operation)| ((*name).into(), operation.clone()))
                .collect(),
            limits: Limits {
                streams_per_connection: streams.unwrap_or(Limits::default().streams_per_connection),
                ..Limits::default()
            },
            ..Policy::default()
        };
        let server = Server::start(policy).await.unwrap();
        let host = Network::direct(crate::SecretKey::generate())
            .bind_execution()
            .await
            .unwrap();
        let device = Network::direct(crate::SecretKey::generate())
            .bind_execution()
            .await
            .unwrap();
        let service = server.service();
        service
            .set_grant(
                device.id(),
                Grant {
                    operations: operations.iter().map(|(name, _)| (*name).into()).collect(),
                    artifacts: true,
                    ..Grant::default()
                },
            )
            .unwrap();
        let port = host
            .bound_sockets()
            .into_iter()
            .find(|address| address.is_ipv4())
            .unwrap()
            .port();
        let address =
            EndpointAddr::from(host.id()).with_ip_addr((Ipv4Addr::LOCALHOST, port).into());
        let stop = CancellationToken::new();
        let behavior = Arc::new(AtomicUsize::new(0));
        let ranges = Arc::new(AtomicUsize::new(0));
        let (submitted, submissions) = mpsc::channel(32);
        let (waiting, waits) = mpsc::channel(32);
        let listener = {
            let host = host.clone();
            let stop = stop.clone();
            let behavior = behavior.clone();
            tokio::spawn(async move {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        incoming = host.accept() => {
                            let Some(incoming) = incoming else { break };
                            let service = service.clone();
                            let behavior = behavior.clone();
                            let ranges = ranges.clone();
                            let submitted = submitted.clone();
                            let waiting = waiting.clone();
                            connections.spawn(async move {
                                let Ok(connection) = incoming.await else { return };
                                let peer = connection.remote_id();
                                if streams.is_some() {
                                    service.requests_observed(&connection, peer, Some(waiting)).await;
                                    return;
                                }
                                let mut requests = JoinSet::new();
                                loop {
                                    tokio::select! {
                                        Some(_) = requests.join_next(), if !requests.is_empty() => (),
                                        wire = network::accept_stream_with_limit(&connection, REQUEST_FRAME) => {
                                            let Ok(mut wire) = wire else { break };
                                            let service = service.clone();
                                            let behavior = behavior.clone();
                                            let ranges = ranges.clone();
                                            let submitted = submitted.clone();
                                            let connection = connection.clone();
                                            requests.spawn(async move {
                                                let Ok(request) = network::receive::<Request>(&mut wire).await else { return };
                                                let id = match &request { Request::Submit(command) => Some(command.id), _ => None };
                                                if matches!(&request, Request::Artifact { .. })
                                                    && behavior.load(Ordering::SeqCst) == 1
                                                    && ranges.fetch_add(1, Ordering::SeqCst) > 0
                                                {
                                                    connection.close(0u32.into(), b"interrupted test transfer");
                                                    return;
                                                }
                                                let mut reply = match service.dispatch(peer, request).await {
                                                    Ok(reply) => reply,
                                                    Err(error) => Reply::Error(Fault::from_error(error)),
                                                };
                                                if let Reply::Artifact(range) = &mut reply {
                                                    if behavior.load(Ordering::SeqCst) == 2 && !range.bytes.is_empty() { range.bytes[0] ^= 1; }
                                                }
                                                if let Some(id) = id {
                                                    if matches!(&reply, Reply::Task(_)) { let _ = submitted.try_send(id); }
                                                }
                                                if id.is_some() && behavior.load(Ordering::SeqCst) == 3 {
                                                    connection.close(0u32.into(), b"lost submission reply");
                                                    return;
                                                }
                                                let _ = network::send(&mut wire, &reply).await;
                                            });
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
            })
        };
        let client = Client::connect(&device, address).await.unwrap();
        Self {
            server,
            host,
            device,
            client,
            submissions,
            waits,
            behavior,
            stop,
            listener,
        }
    }

    pub async fn reconnect(&self) -> Client {
        let port = self
            .host
            .bound_sockets()
            .into_iter()
            .find(|address| address.is_ipv4())
            .unwrap()
            .port();
        let address =
            EndpointAddr::from(self.host.id()).with_ip_addr((Ipv4Addr::LOCALHOST, port).into());
        Client::connect(&self.device, address).await.unwrap()
    }

    pub async fn shutdown(self) {
        self.stop.cancel();
        self.listener.await.unwrap();
        self.server.shutdown().await;
        tokio::join!(self.host.close(), self.device.close());
    }
}

#[tokio::test]
async fn execution_abandoned_wait_releases_only_stream_without_cancelling_task() {
    let mut peer = Peer::start_bounded(&[("hold", operation("exec /bin/sleep 30"))], 1).await;
    let id = Command::new("hold", 1);
    let id = peer.client.submit(id).await.unwrap().id;
    let waiter = {
        let client = peer.client.clone();
        tokio::spawn(async move {
            client
                .wait(id, client.transport_config().wait_timeout)
                .await
        })
    };
    assert_eq!(peer.waits.recv().await.unwrap(), id);
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    let task = tokio::time::timeout(Duration::from_secs(1), peer.client.status(id))
        .await
        .expect("abandoned wait retained the only request slot")
        .unwrap();
    assert!(!task.status.finished());
    peer.client.cancel(id).await.unwrap();
    assert_eq!(
        peer.client
            .wait(id, Duration::from_secs(1))
            .await
            .unwrap()
            .status,
        Status::Cancelled
    );
    peer.shutdown().await;
}
