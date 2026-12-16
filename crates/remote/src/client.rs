use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, TransportAddr,
    endpoint::{Connection, PathEventStream},
};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Network, Request, Response, Result, SessionId,
    network::{self, Wire},
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DIAL_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_DELAYS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(100),
    Duration::from_millis(300),
];

/// The transport lifecycle. Reconnection never restores writer authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    Connected,
    Reconnecting,
    Disconnected,
    Closed,
}

/// An owned snapshot of a QUIC path, including the selected transmission path.
#[derive(Clone, Debug)]
pub struct ClientPath {
    pub remote: TransportAddr,
    pub selected: bool,
    pub direct: bool,
    pub rtt: Duration,
}

/// An authenticated native client. Clones share one ordered command stream.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    endpoint: Endpoint,
    addr: EndpointAddr,
    state: Mutex<State>,
    lifecycle: watch::Sender<Lifecycle>,
    generation: AtomicU64,
    closed: CancellationToken,
}

#[derive(Default)]
struct State {
    live: Option<Live>,
    attachment: Option<SessionId>,
}
struct Live {
    connection: Connection,
    wire: Wire,
}

// An exchange can be cancelled after any byte was sent. Closing its connection
// prevents the next command from consuming the cancelled command's response.
struct Exchange {
    connection: Connection,
    armed: bool,
}
impl Exchange {
    fn new(connection: &Connection) -> Self {
        Self {
            connection: connection.clone(),
            armed: true,
        }
    }
    fn complete(&mut self) {
        self.armed = false;
    }
}
impl Drop for Exchange {
    fn drop(&mut self) {
        if self.armed {
            self.connection
                .close(1u32.into(), b"cancelled or failed exchange");
        }
    }
}

impl Client {
    pub async fn connect(network: Network, addr: EndpointAddr) -> Result<Self> {
        let endpoint = deadline(network.bind(), REQUEST_TIMEOUT).await?;
        let (lifecycle, _) = watch::channel(Lifecycle::Disconnected);
        let client = Self {
            inner: Arc::new(Inner {
                endpoint,
                addr,
                state: Mutex::new(State::default()),
                lifecycle,
                generation: AtomicU64::new(0),
                closed: CancellationToken::new(),
            }),
        };
        client.reconnect().await?;
        Ok(client)
    }

    pub fn id(&self) -> EndpointId {
        self.inner.endpoint.id()
    }

    pub fn lifecycle(&self) -> Lifecycle {
        *self.inner.lifecycle.borrow()
    }

    /// Subscribe before inspecting state to avoid missing a transition.
    pub fn subscribe_lifecycle(&self) -> watch::Receiver<Lifecycle> {
        self.inner.lifecycle.subscribe()
    }

    /// Calls are never replayed unless they are read-only requests.
    /// A transport failure after a mutation starts returns `Error::Uncertain`.
    pub async fn call(&self, request: Request) -> Result<Response> {
        let safe = safe_read(&request);
        for attempt in 0..2 {
            let result = if independent(&request) {
                self.independent(&request).await
            } else {
                self.ordered(&request).await
            };
            match result {
                Err(error) if safe && transport_error(&error) && attempt == 0 => {
                    self.reconnect_inner(false).await?;
                }
                other => return other,
            }
        }
        unreachable!("the second attempt returns")
    }

    async fn ordered(&self, request: &Request) -> Result<Response> {
        let mut state = self.lock().await?;
        let live = state.live.as_mut().ok_or_else(disconnected)?;
        if live.connection.close_reason().is_some() {
            return Err(disconnected());
        }
        let mut exchange = Exchange::new(&live.connection);
        let result = self
            .until_closed(deadline(
                async {
                    network::send(&mut live.wire, request).await?;
                    network::receive::<Response>(&mut live.wire).await
                },
                REQUEST_TIMEOUT,
            ))
            .await;
        match result {
            Ok(response) => {
                exchange.complete();
                if let Response::Attached(session) = &response {
                    state.attachment = Some(*session);
                }
                response_result(response)
            }
            Err(error) => Err(exchange_error(request, error)),
        }
    }

    async fn independent(&self, request: &Request) -> Result<Response> {
        let connection = self.connection().await?;
        self.exchange_on(&connection, request).await
    }

    pub(crate) async fn file_call(
        &self,
        connection: &Connection,
        request: Request,
    ) -> Result<Response> {
        self.exchange_on(connection, &request).await
    }

    async fn exchange_on(&self, connection: &Connection, request: &Request) -> Result<Response> {
        // Read-only streams are independent. Cancelling a watch must not
        // tear down the command stream or release its writer lease.
        let mut exchange =
            matches!(request, Request::Upload { .. }).then(|| Exchange::new(connection));
        let work = async {
            // Opening and sending a Watch still have deadlines; waiting for an
            // update does not. Idle readers must not generate reconnect traffic.
            let mut wire = deadline(
                async {
                    let mut wire = network::open(&connection).await?;
                    network::send(&mut wire, request).await?;
                    Ok(wire)
                },
                REQUEST_TIMEOUT,
            )
            .await?;
            if matches!(request, Request::Watch { .. }) {
                network::receive::<Response>(&mut wire).await
            } else {
                deadline(network::receive::<Response>(&mut wire), REQUEST_TIMEOUT).await
            }
        };
        match self.until_closed(work).await {
            Ok(response) => {
                if let Some(guard) = &mut exchange {
                    guard.complete();
                }
                response_result(response)
            }
            Err(error) => Err(exchange_error(request, error)),
        }
    }

    /// Replace the transport with bounded retry backoff and restore attachment.
    /// Writer authority and input are never restored or replayed.
    pub async fn reconnect(&self) -> Result<()> {
        self.reconnect_inner(true).await
    }

    async fn reconnect_inner(&self, force: bool) -> Result<()> {
        let mut state = self.lock().await?;
        if !force
            && state
                .live
                .as_ref()
                .is_some_and(|live| live.connection.close_reason().is_none())
        {
            return Ok(());
        }
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(live) = state.live.take() {
            live.connection.close(0u32.into(), b"reconnecting");
        }
        self.inner.lifecycle.send_replace(Lifecycle::Reconnecting);
        let mut transition = Reconnecting {
            inner: &self.inner,
            complete: false,
        };
        let mut error = disconnected();
        for delay in RETRY_DELAYS {
            if !delay.is_zero() {
                self.until_closed(async {
                    tokio::time::sleep(delay).await;
                    Ok(())
                })
                .await?;
            }
            match self
                .until_closed(deadline(self.establish(state.attachment), DIAL_TIMEOUT))
                .await
            {
                Ok(live) => {
                    let connection = live.connection.clone();
                    state.live = Some(live);
                    self.inner.lifecycle.send_replace(Lifecycle::Connected);
                    transition.complete = true;
                    self.monitor(connection);
                    return Ok(());
                }
                Err(failure) => {
                    if !transport_error(&failure) {
                        return Err(failure);
                    }
                    error = failure;
                }
            }
        }
        Err(error)
    }

    async fn establish(&self, attachment: Option<SessionId>) -> Result<Live> {
        let connection = network::dial(&self.inner.endpoint, self.inner.addr.clone()).await?;
        let mut exchange = Exchange::new(&connection);
        let mut wire = network::open(&connection).await?;
        // Establish the ordered command stream before any independent stream.
        network::send(&mut wire, &Request::List).await?;
        match response_result(network::receive(&mut wire).await?)? {
            Response::Sessions(_) => {}
            _ => return Err(Error::Invalid("unexpected initialization response".into())),
        }
        if let Some(session) = attachment {
            network::send(&mut wire, &Request::Attach { session }).await?;
            match response_result(network::receive(&mut wire).await?)? {
                Response::Attached(attached) if attached == session => {}
                _ => return Err(Error::Invalid("unexpected attachment response".into())),
            }
        }
        exchange.complete();
        Ok(Live { connection, wire })
    }

    fn monitor(&self, connection: Connection) {
        let inner = Arc::downgrade(&self.inner);
        let generation = self.inner.generation.load(Ordering::SeqCst);
        let closed = self.inner.closed.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = closed.cancelled() => return,
                _ = connection.closed() => {}
            }
            if let Some(inner) = inner.upgrade() {
                // Locking serializes this notification with reconnect publication.
                let _state = inner.state.lock().await;
                if inner.generation.load(Ordering::SeqCst) == generation
                    && !inner.closed.is_cancelled()
                {
                    inner.lifecycle.send_replace(Lifecycle::Disconnected);
                }
            }
        });
    }

    /// Close the current transport without discarding the local endpoint identity.
    pub async fn disconnect(&self) {
        let mut state = self.inner.state.lock().await;
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(live) = state.live.take() {
            live.connection.close(0u32.into(), b"disconnected");
        }
        if !self.inner.closed.is_cancelled() {
            self.inner.lifecycle.send_replace(Lifecycle::Disconnected);
        }
    }

    /// Permanently close this client and interrupt all outstanding calls.
    pub async fn close(&self) {
        self.inner.closed.cancel();
        self.inner.lifecycle.send_replace(Lifecycle::Closed);
        // Closing the endpoint interrupts commands even while they own the mutex.
        self.inner.endpoint.close().await;
        let _state = self.inner.state.lock().await;
        self.inner.lifecycle.send_replace(Lifecycle::Closed);
    }

    pub async fn paths(&self) -> Result<Vec<ClientPath>> {
        let connection = self.connection().await?;
        Ok(connection
            .paths()
            .iter()
            .map(|path| ClientPath {
                remote: path.remote_addr().clone(),
                selected: path.is_selected(),
                direct: path.is_ip(),
                rtt: path.rtt(),
            })
            .collect())
    }

    /// Native path events include migration, closure, and lag notifications.
    /// This stream ends on connection loss; subscribe again after reconnecting.
    pub async fn path_events(&self) -> Result<PathEventStream> {
        Ok(self.connection().await?.path_events())
    }

    /// Notify Iroh when the embedding platform detects a network change.
    pub async fn network_change(&self) -> Result<()> {
        self.until_closed(async {
            self.inner.endpoint.network_change().await;
            Ok(())
        })
        .await
    }

    pub(crate) async fn connection(&self) -> Result<Connection> {
        let state = self.lock().await?;
        let live = state.live.as_ref().ok_or_else(disconnected)?;
        if live.connection.close_reason().is_some() {
            return Err(disconnected());
        }
        Ok(live.connection.clone())
    }

    async fn lock(&self) -> Result<tokio::sync::MutexGuard<'_, State>> {
        self.until_closed(async {
            tokio::time::timeout(REQUEST_TIMEOUT, self.inner.state.lock())
                .await
                .map_err(|_| Error::Disconnected("command queue deadline exceeded".into()))
        })
        .await
    }

    async fn until_closed<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            _ = self.inner.closed.cancelled() => Err(Error::Disconnected("client is closed".into())),
            result = work => result,
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.closed.cancel();
        if let Some(live) = self.state.get_mut().live.take() {
            live.connection.close(0u32.into(), b"client dropped");
        }
    }
}

struct Reconnecting<'a> {
    inner: &'a Inner,
    complete: bool,
}
impl Drop for Reconnecting<'_> {
    fn drop(&mut self) {
        if !self.complete && !self.inner.closed.is_cancelled() {
            self.inner.lifecycle.send_replace(Lifecycle::Disconnected);
        }
    }
}

async fn deadline<T>(work: impl Future<Output = Result<T>>, duration: Duration) -> Result<T> {
    tokio::time::timeout(duration, work)
        .await
        .map_err(|_| Error::Disconnected("remote request deadline exceeded".into()))?
}
fn disconnected() -> Error {
    Error::Disconnected("connection is not open".into())
}
fn independent(request: &Request) -> bool {
    matches!(
        request,
        Request::Watch { .. } | Request::Download { .. } | Request::Upload { .. }
    )
}
fn safe_read(request: &Request) -> bool {
    matches!(
        request,
        Request::List
            | Request::Sync { .. }
            | Request::Watch { .. }
            | Request::Receipt { .. }
            | Request::History { .. }
            | Request::Checkpoint
            | Request::Download { .. }
    )
}
fn transport_error(error: &Error) -> bool {
    matches!(error, Error::Disconnected(_) | Error::Io(_))
}
fn exchange_error(request: &Request, error: Error) -> Error {
    if !safe_read(request) && transport_error(&error) {
        Error::Uncertain(error.to_string())
    } else {
        error
    }
}
fn response_result(response: Response) -> Result<Response> {
    match response {
        Response::Failure(message) => Err(Error::Remote(message)),
        Response::Uncertain(message) => Err(Error::Uncertain(message)),
        other => Ok(other),
    }
}
