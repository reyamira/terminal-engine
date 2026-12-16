use crate::{
    Access, EndpointAddr, EndpointId, Error, Files, Host, Network, Request, Response, Result, Uuid,
    network,
};
use futures_util::{StreamExt, stream::FuturesUnordered};
use iroh::endpoint::Connection;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const CLIENTS: usize = 32;
const AUX_STREAMS: usize = 4;
// Limit incomplete handshakes and stalled sends, not an idle user's thinking time.
const HANDSHAKE: Duration = Duration::from_secs(10);
const REPLY: Duration = Duration::from_secs(30);

struct Service {
    host: Host,
    files: Option<Files>,
}

/// A changed grant terminates old connections even if a peer is immediately re-added.
#[derive(Clone)]
struct Grant {
    access: Access,
    end: CancellationToken,
}

type Peers = HashMap<EndpointId, Grant>;

/// An authenticated listener with a single host-owned set of sessions.
/// Dropping the server requests shutdown. Await `shutdown` for deterministic cleanup.
pub struct Server {
    endpoint: iroh::Endpoint,
    grants: watch::Sender<Peers>,
    stop: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl Server {
    pub async fn bind(
        network: Network,
        host: Host,
        peers: HashMap<EndpointId, Access>,
        files: Option<Files>,
    ) -> Result<Self> {
        let endpoint = network.bind().await?;
        let stop = CancellationToken::new();
        let (grants, registry) = watch::channel(
            peers
                .into_iter()
                .map(|(id, access)| {
                    (
                        id,
                        Grant {
                            access,
                            end: stop.child_token(),
                        },
                    )
                })
                .collect(),
        );
        let service = Arc::new(Service { host, files });
        let task = tokio::spawn(serve(endpoint.clone(), service, registry, stop.clone()));
        Ok(Self {
            endpoint,
            grants,
            stop,
            task: Some(task),
        })
    }

    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Replace or revoke this peer's local authorization. Already admitted writes
    /// are not undone by closing a connection.
    pub fn set_access(&self, peer: EndpointId, access: Option<Access>) {
        self.grants.send_modify(|grants| {
            if let Some(old) = grants.remove(&peer) {
                old.end.cancel();
            }
            if let Some(access) = access {
                grants.insert(
                    peer,
                    Grant {
                        access,
                        end: self.stop.child_token(),
                    },
                );
            }
        });
    }

    pub async fn shutdown(mut self) {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn serve(
    endpoint: iroh::Endpoint,
    service: Arc<Service>,
    peers: watch::Receiver<Peers>,
    stop: CancellationToken,
) {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _=stop.cancelled()=>break,
            Some(_)=clients.join_next(), if !clients.is_empty()=>{},
            incoming=endpoint.accept()=>{
                let Some(incoming)=incoming else {break};
                if clients.len()>=CLIENTS {incoming.refuse();continue;}
                let (service,peers,stop)=(service.clone(),peers.clone(),stop.clone());
                clients.spawn(async move {
                    let conn=tokio::select!{
                        _=stop.cancelled()=>return,
                        ready=timeout(HANDSHAKE,network::accept(incoming))=>match ready {Ok(Ok(c))=>c,_=>return},
                    };
                    let peer=conn.remote_id();
                    let Some(grant)=peers.borrow().get(&peer).cloned() else {
                        conn.close(1u32.into(),b"unpaired");return;
                    };
                    let session = ConnectionState { id:Uuid::new_v4(), peer, access:grant.access, service:&service };
                    // Drop all dispatch futures before releasing leases and staged files.
                    tokio::select! {
                        biased;
                        _=grant.end.cancelled()=>{},
                        _=conn.closed()=>{},
                        _=session.run(&conn)=>{},
                    }
                    conn.close(0u32.into(),b"closed");
                    service.host.disconnect(session.id).await;
                    if let Some(files)=&service.files {files.disconnect(session.id).await;}
                });
            }
        }
    }
    stop.cancel();
    while clients.join_next().await.is_some() {}
    endpoint.close().await;
}

struct ConnectionState<'a> {
    id: Uuid,
    peer: EndpointId,
    access: Access,
    service: &'a Service,
}

impl ConnectionState<'_> {
    async fn run(&self, conn: &Connection) -> Result<()> {
        let wire = timeout(HANDSHAKE, network::accept_stream(conn))
            .await
            .map_err(|_| Error::Busy)??;
        let commands = self.commands(wire);
        tokio::pin!(commands);
        let mut background = FuturesUnordered::new();
        loop {
            tokio::select! {
                result=&mut commands=>return result,
                Some(_)=background.next(), if !background.is_empty()=>{},
                stream=network::accept_stream(conn), if background.len()<AUX_STREAMS=>{
                    background.push(self.auxiliary(stream?));
                }
            }
        }
    }

    async fn commands(&self, mut wire: network::Wire) -> Result<()> {
        loop {
            let request = network::receive::<Request>(&mut wire).await?;
            let result = match request {
                Request::Watch { .. } | Request::Upload { .. } | Request::Download { .. } => {
                    Err(Error::Invalid("use a separate stream".into()))
                }
                _ => {
                    self.service
                        .host
                        .call(self.id, self.peer, self.access, request)
                        .await
                }
            };
            reply(&mut wire, result).await?;
        }
    }

    async fn auxiliary(&self, mut wire: network::Wire) -> Result<()> {
        let request = timeout(HANDSHAKE, network::receive::<Request>(&mut wire))
            .await
            .map_err(|_| Error::Busy)??;
        let result = match request {
            Request::Watch { .. } => tokio::select! {
                _=network::receive::<Request>(&mut wire)=>return Ok(()),
                response=self.service.host.call(self.id,self.peer,self.access,request)=>response,
            },
            Request::Upload { .. } | Request::Download { .. } => match &self.service.files {
                Some(files) if self.access.files => files.call(self.id, request).await,
                _ => Err(Error::Denied),
            },
            _ => Err(Error::Invalid("use the ordered command stream".into())),
        };
        reply(&mut wire, result).await
    }
}

async fn reply(wire: &mut network::Wire, result: Result<Response>) -> Result<()> {
    let value = result.unwrap_or_else(|error| match error {
        Error::Uncertain(message) => Response::Uncertain(message),
        other => Response::Failure(other.to_string()),
    });
    timeout(REPLY, network::send(wire, &value))
        .await
        .map_err(|_| Error::Busy)?
}
