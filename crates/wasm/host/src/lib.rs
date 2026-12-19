mod delta;
pub mod limits;
pub use limits::Limits;
mod graphics;
pub mod session;
mod token;

use anyhow::{Context, Result};
use axum::{
    Router,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::SinkExt;
use serde::{Deserialize, Serialize};
use session::{BrowserInput, InputOutcome, Session};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Semaphore, broadcast, watch};
use uuid::Uuid;

pub const MAX_INPUT_BYTES: usize = 16 * 1024;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
pub const MAX_RECEIPTS: usize = 1024;
pub const MAX_PENDING_INPUTS: usize = 32;
const IO_DEADLINE: Duration = Duration::from_secs(5);
const WRITE_DEADLINE: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct Gateway {
    state: Arc<Shared>,
}
struct Shared {
    session: Session,
    token: Arc<token::Token>,
    port: u16,
    access: Mutex<Access>,
    writer: watch::Sender<Option<u64>>,
    revoked: watch::Sender<bool>,
    receipts: broadcast::Sender<(Uuid, ReceiptStatus)>,
    peers: Arc<Semaphore>,
    next_peer: AtomicU64,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    limits: Limits,
}
#[derive(Default)]
struct Access {
    writer: Option<(u64, Arc<AtomicBool>)>,
    receipts: HashMap<Uuid, ReceiptStatus>,
    completed: VecDeque<Uuid>,
    pending: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReceiptStatus {
    Queued,
    Written,
    Interrupted,
    Rejected,
    Unknown,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Client {
    Attach {
        token: String,
        #[serde(default)]
        deltas: bool,
    },
    Claim,
    Input {
        id: Uuid,
        seq: u64,
        #[serde(flatten)]
        input: BrowserInput,
    },
    Resize {
        columns: u16,
        rows: u16,
    },
    Scroll {
        lines: i32,
    },
    Receipt {
        id: Uuid,
    },
    Ack {
        #[serde(default, rename = "frameId")]
        frame_id: Option<u64>,
    },
}

impl Gateway {
    pub fn new(session: Session, token_file: PathBuf, address: SocketAddr) -> Result<Self> {
        let limits = session.limits();
        Self::with_limits(session, token_file, address, limits)
    }

    pub fn with_limits(
        session: Session,
        token_file: PathBuf,
        address: SocketAddr,
        limits: Limits,
    ) -> Result<Self> {
        limits.validate()?;
        anyhow::ensure!(
            session.limits() == limits,
            "gateway and session limits must match"
        );
        anyhow::ensure!(
            address.ip().is_loopback(),
            "browser host must bind a loopback address"
        );
        let token = Arc::new(token::Token::load(&token_file)?);
        let state = Arc::new(Shared {
            session,
            token: token.clone(),
            port: address.port(),
            access: Mutex::new(Access::default()),
            writer: watch::channel(None).0,
            revoked: watch::channel(false).0,
            receipts: broadcast::channel(limits.max_pending_inputs.max(128)).0,
            peers: Arc::new(Semaphore::new(limits.max_peers)),
            next_peer: AtomicU64::new(1),
            watcher: Mutex::new(None),
            limits,
        });
        let weak = Arc::downgrade(&state);
        let watcher = token.watch(move || {
            if let Some(state) = weak.upgrade() {
                state.revoke();
            }
        })?;
        // Subscribe before checking, so startup replacement cannot bypass revocation.
        anyhow::ensure!(
            token.matches(&std::fs::read_to_string(&token_file)?.trim()),
            "token changed during startup"
        );
        *state.watcher.lock().unwrap() = Some(watcher);
        Ok(Self { state })
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/attach", get(upgrade))
            .route("/", get(index))
            .route("/{*path}", get(asset))
            .with_state(self.state.clone())
    }

    pub fn shutdown(&self) {
        self.state.revoke();
        self.state.session.shutdown();
    }
}

impl Shared {
    fn revoke(&self) {
        self.token.revoke();
        let mut access = self.access.lock().unwrap();
        if let Some((_, lease)) = access.writer.take() {
            lease.store(false, Ordering::Release);
        }
        self.session.wake();
        self.writer.send_replace(None);
        self.revoked.send_replace(true);
    }
    fn release(&self, peer: u64) {
        let mut access = self.access.lock().unwrap();
        if access.writer.as_ref().is_some_and(|(id, _)| *id == peer) {
            if let Some((_, lease)) = access.writer.take() {
                lease.store(false, Ordering::Release);
            }
            self.session.wake();
            self.writer.send_replace(None);
        }
    }
    fn claim(&self, peer: u64) -> bool {
        let mut access = self.access.lock().unwrap();
        if *self.revoked.borrow() {
            return false;
        }
        if access.writer.is_none() {
            access.writer = Some((peer, Arc::new(AtomicBool::new(true))));
            self.writer.send_replace(Some(peer));
        }
        access.writer.as_ref().is_some_and(|(id, _)| *id == peer)
    }
    fn receipt(&self, id: Uuid) -> ReceiptStatus {
        self.access
            .lock()
            .unwrap()
            .receipts
            .get(&id)
            .copied()
            .unwrap_or(ReceiptStatus::Unknown)
    }
    fn input(
        self: &Arc<Self>,
        peer: u64,
        id: Uuid,
        input: BrowserInput,
        valid_size: bool,
    ) -> ReceiptStatus {
        let mut access = self.access.lock().unwrap();
        if let Some(status) = access.receipts.get(&id) {
            return *status;
        }
        let lease = access
            .writer
            .as_ref()
            .filter(|(owner, _)| *owner == peer)
            .map(|(_, lease)| lease.clone());
        let status =
            if !valid_size || lease.is_none() || access.pending >= self.limits.max_pending_inputs {
                ReceiptStatus::Rejected
            } else {
                ReceiptStatus::Queued
            };
        while access.receipts.len() >= self.limits.max_receipts {
            if let Some(oldest) = access.completed.pop_front() {
                access.receipts.remove(&oldest);
            } else {
                return ReceiptStatus::Rejected;
            }
        }
        access.receipts.insert(id, status);
        if status != ReceiptStatus::Queued {
            access.completed.push_back(id);
            return status;
        }
        let lease = lease.unwrap();
        let receiver = match self.session.queue_input(input, lease.clone()) {
            Ok(receiver) => receiver,
            Err(_) => {
                access.receipts.insert(id, ReceiptStatus::Rejected);
                access.completed.push_back(id);
                return ReceiptStatus::Rejected;
            }
        };
        access.pending += 1;
        drop(access);
        let state = self.clone();
        tokio::spawn(async move {
            let status = match tokio::time::timeout(WRITE_DEADLINE, receiver).await {
                Ok(Ok(Ok(InputOutcome::Written))) => ReceiptStatus::Written,
                Ok(Ok(Ok(InputOutcome::Rejected))) => ReceiptStatus::Rejected,
                Ok(Ok(Ok(InputOutcome::Interrupted))) | Ok(Ok(Err(_))) | Ok(Err(_)) => {
                    ReceiptStatus::Interrupted
                }
                Err(_) => {
                    lease.store(false, Ordering::Release);
                    state.session.wake();
                    state.release(peer);
                    ReceiptStatus::Interrupted
                }
            };
            let mut access = state.access.lock().unwrap();
            access.pending -= 1;
            access.receipts.insert(id, status);
            access.completed.push_back(id);
            drop(access);
            let _ = state.receipts.send((id, status));
        });
        status
    }
}

async fn upgrade(
    State(state): State<Arc<Shared>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let valid = host.is_some_and(|host| {
        (host == format!("127.0.0.1:{}", state.port) || host == format!("localhost:{}", state.port))
            && origin == Some(format!("http://{host}").as_str())
    });
    if !valid {
        return (StatusCode::FORBIDDEN, "same-origin attachment required").into_response();
    }
    let Ok(permit) = state.peers.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    ws.max_message_size(state.limits.max_message_bytes)
        .max_frame_size(state.limits.max_message_bytes)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            let _ = connection(socket, state).await;
        })
        .into_response()
}

struct Peer {
    id: u64,
    state: Arc<Shared>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.state.release(self.id);
        self.state.session.remove_view(self.id);
    }
}

async fn send(socket: &mut WebSocket, value: &impl Serialize) -> Result<()> {
    let json = limits::serialize(value, Limits::default().max_frame_bytes)?;
    send_json(socket, json).await
}

async fn send_json(socket: &mut WebSocket, json: String) -> Result<()> {
    tokio::time::timeout(IO_DEADLINE, socket.send(Message::Text(json.into())))
        .await
        .context("slow peer")??;
    Ok(())
}
async fn error(socket: &mut WebSocket, message: &str) -> Result<()> {
    send(
        socket,
        &serde_json::json!({"type":"error","message":message}),
    )
    .await
}
async fn receipt(socket: &mut WebSocket, id: Uuid, status: ReceiptStatus) -> Result<()> {
    send(
        socket,
        &serde_json::json!({"type":"receipt","id":id,"status":status}),
    )
    .await
}
fn parse(text: &str) -> Result<Client> {
    let mut value: serde_json::Value = serde_json::from_str(text)?;
    if value["type"] == "input" && value.get("kind").is_none() {
        value["kind"] = "text".into();
    }
    Ok(serde_json::from_value(value)?)
}

async fn connection(mut socket: WebSocket, state: Arc<Shared>) -> Result<()> {
    let first = tokio::time::timeout(IO_DEADLINE, socket.recv())
        .await?
        .context("missing attach")??;
    let Message::Text(first) = first else {
        return Ok(());
    };
    let Ok(Client::Attach { token, deltas }) = parse(&first) else {
        error(&mut socket, "attach required").await?;
        return Ok(());
    };
    if !state.token.matches(&token) {
        error(&mut socket, "authentication failed").await?;
        return Ok(());
    }
    let peer = Peer {
        id: state.next_peer.fetch_add(1, Ordering::Relaxed),
        state: state.clone(),
    };
    let mut revoked = state.revoked.subscribe();
    let mut writer = state.writer.subscribe();
    let mut frames = state.session.subscribe();
    let mut receipts = state.receipts.subscribe();
    state.session.create_view(peer.id).await?;
    send(
        &mut socket,
        &serde_json::json!({"type":"attached","limits":state.limits}),
    )
    .await?;
    send(
        &mut socket,
        &serde_json::json!({"type":"writer","active":false}),
    )
    .await?;
    let mut pending_frame = false;
    let mut dirty_frame = true;
    let mut sequence = 0u64;
    let mut interested = HashSet::new();
    let mut delivery = delta::Delivery::new(deltas);
    loop {
        let is_revoked = *revoked.borrow();
        if is_revoked {
            error(&mut socket, "token revoked").await?;
            break;
        }
        if dirty_frame && !pending_frame {
            let frame = state.session.snapshot_view(peer.id).await?;
            let json = delivery.prepare(frame, state.limits.max_frame_bytes)?;
            send_json(&mut socket, json).await?;
            pending_frame = true;
            dirty_frame = false;
        }
        tokio::select! {
            changed = revoked.changed() => { changed?; },
            changed = writer.changed() => {
                changed?;
                let active = *writer.borrow_and_update() == Some(peer.id);
                send(&mut socket, &serde_json::json!({"type":"writer","active":active})).await?;
            },
            changed = frames.changed() => { changed?; frames.borrow_and_update(); dirty_frame = true; },
            update = receipts.recv() => {
                let (id,status) = update?;
                if interested.remove(&id) { receipt(&mut socket,id,status).await?; }
            },
            message = socket.recv() => {
                let Some(message) = message else { break; };
                let message = message?;
                let text = match message { Message::Text(text) => text, Message::Close(_) => break, Message::Ping(_) | Message::Pong(_) => continue, _ => { error(&mut socket,"text messages required").await?; continue; } };
                let client = match parse(&text) { Ok(client) => client, Err(_) => { error(&mut socket,"invalid message").await?; continue; } };
                match client {
                    Client::Attach { .. } => error(&mut socket,"already attached").await?,
                    Client::Claim => { let active = state.claim(peer.id); send(&mut socket,&serde_json::json!({"type":"writer","active":active})).await?; },
                    Client::Input { id, seq, input } => {
                        if sequence.checked_add(1) != Some(seq) {
                            let status = state.receipt(id);
                            if status == ReceiptStatus::Unknown { error(&mut socket,"input sequence rejected").await?; }
                            else {
                                if status == ReceiptStatus::Queued { interested.insert(id); }
                                receipt(&mut socket,id,status).await?;
                            }
                            continue;
                        }
                        sequence = seq;
                        let payload_bytes = match &input {
                            BrowserInput::Text { text } | BrowserInput::Key { text, .. } | BrowserInput::Paste { text, .. } => text.len(),
                            BrowserInput::Mouse { .. } => 0,
                        };
                        let status = state.input(peer.id,id,input,payload_bytes <= state.limits.max_input_bytes);
                        if status == ReceiptStatus::Queued { interested.insert(id); }
                        receipt(&mut socket,id,status).await?;
                    },
                    Client::Receipt { id } => {
                        let status = state.receipt(id);
                        if status == ReceiptStatus::Queued { interested.insert(id); }
                        receipt(&mut socket,id,status).await?;
                    },
                    Client::Resize { columns,rows } => {
                        let is_writer = *writer.borrow() == Some(peer.id);
                        if !is_writer { error(&mut socket,"writer required").await?; }
                        else if state.limits.validate_viewport(columns,rows).is_err() { error(&mut socket,"resize limit exceeded").await?; }
                        else if state.session.resize(columns,rows).await.is_err() { error(&mut socket,"resize failed").await?; }
                        else { delivery.reset(); }
                    },
                    Client::Scroll { lines } => {
                        if !(-10000..=10000).contains(&lines) { error(&mut socket,"scroll limit exceeded").await?; }
                        else { state.session.scroll_view(peer.id,lines).await?; dirty_frame = true; }
                    },
                    Client::Ack { frame_id } => { if delivery.ack(frame_id) { pending_frame = false; } },
                }
            }
        }
    }
    let _ = socket.close().await;
    Ok(())
}

async fn index(State(state): State<Arc<Shared>>) -> Response {
    serve_asset(&state, "live.html").await
}
async fn asset(State(state): State<Arc<Shared>>, Path(path): Path<String>) -> Response {
    serve_asset(&state, &path).await
}
async fn serve_asset(state: &Shared, path: &str) -> Response {
    // Keep the development server and the portable binary on the same allowlist.
    macro_rules! assets {
        ($($name:literal => $mime:literal),+ $(,)?) => {
            match path {
                $($name => {
                    #[cfg(feature = "bundled-assets")]
                    let bytes = &include_bytes!(concat!("../../example/", $name))[..];
                    #[cfg(not(feature = "bundled-assets"))]
                    let Some(bytes) = read_asset(state, path).await else {
                        return StatusCode::NOT_FOUND.into_response();
                    };
                    ($mime, bytes)
                },)+
                _ => return StatusCode::NOT_FOUND.into_response(),
            }
        };
    }
    #[cfg(feature = "bundled-assets")]
    let _ = state;
    let (content_type, bytes) = assets! {
        "live.html" => "text/html; charset=utf-8",
        "index.html" => "text/html; charset=utf-8",
        "live.js" => "text/javascript",
        "view.js" => "text/javascript",
        "input.js" => "text/javascript",
        "graphics.js" => "text/javascript",
        "connection.js" => "text/javascript",
        "client.js" => "text/javascript",
        "delta.js" => "text/javascript",
        "replay.js" => "text/javascript",
        "pkg/terminal_engine_wasm.js" => "text/javascript",
        "live.css" => "text/css",
        "view.css" => "text/css",
        "pkg/terminal_engine_wasm_bg.wasm" => "application/wasm",
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        bytes,
    )
        .into_response()
}

#[cfg(not(feature = "bundled-assets"))]
async fn read_asset(state: &Shared, path: &str) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../example");
    let root = tokio::fs::canonicalize(root).await.ok()?;
    let path = tokio::fs::canonicalize(root.join(path)).await.ok()?;
    if !path.starts_with(&root) {
        return None;
    }
    let mut file = tokio::fs::File::open(&path).await.ok()?;
    let metadata = file.metadata().await.ok()?;
    if !metadata.is_file() || state.token.is_asset(&path, &metadata) {
        return None;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await.ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests;
