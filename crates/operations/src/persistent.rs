//! Persistent, host-authorized live sessions over a private Unix socket.
//!
//! `attach` and `spawn` preserve their existing snapshot responses. `sync` returns
//! `{"kind":"full","cursor":...,"state":...}` initially or after a gap, and
//! `{"kind":"updates","cursor":...,"updates":[{"sequence":...,"delta":{"set":{...}}}]}`
//! for a retained cursor. Apply each delta by replacing the named top-level
//! snapshot fields. Save the returned cursor only after applying all updates.
//! Reconnect with `attach`, then `sync` with the saved cursor. Input ownership
//! never survives disconnect, and a cursor never grants input permission.
//! JSON lines, including the newline and response envelope, are limited to 1 MiB.
//! Oversized update batches fall back to full state. If full state cannot fit,
//! `sync` fails with `response_too_large` and returns no cursor or partial state.
//! The host admits 64 clients and 8 MiB of queued/in-flight request frames, with
//! at most 16 queued requests per client. It closes overloaded connections.
//! Idle connections have no deadline. Once a request starts, its line must finish
//! within 60 seconds. Replies have a 5-second deadline, including cancellation
//! receipts. Disconnect releases input ownership before waiting for reply delivery.

use crate::{
    Client,
    contract::Failure,
    local_socket::{self, SocketGuard},
};
use opcon::Surface;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, num::NonZeroUsize, path::Path, sync::Arc, time::Duration};
use terminal_engine::{
    SessionId,
    attachment::{Attachment, AttachmentError, AttachmentRegistry, SyncCursor, WriterLease},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

type Result<T, E = Failure> = std::result::Result<T, E>;

const MAX_CLIENTS: usize = 64;
const MAX_QUEUED_BYTES: usize = 8 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const SUCCESS_FRAME_OVERHEAD: usize = b"{\"ok\":true,\"result\":}\n".len();
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchCall {
    tool: String,
    #[serde(default = "empty_arguments")]
    arguments: Value,
}
fn empty_arguments() -> Value {
    json!({})
}
fn failure(code: &str, message: impl ToString) -> Failure {
    Failure {
        code: code.into(),
        message: message.to_string(),
    }
}
fn attachment_error(error: AttachmentError) -> Failure {
    failure(
        match error {
            AttachmentError::MissingSession => "missing_session",
            AttachmentError::StaleAttachment => "stale_attachment",
            AttachmentError::WriterOwned => "input_owned",
            AttachmentError::StaleWriter => "input_required",
        },
        error,
    )
}

#[derive(Serialize)]
struct Patch {
    set: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    remove: Vec<String>,
    #[serde(skip)]
    bytes: usize,
}

struct CountBytes(usize);
impl std::io::Write for CountBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn fits_response(result: &impl Serialize) -> bool {
    let mut counter = CountBytes(SUCCESS_FRAME_OVERHEAD);
    serde_json::to_writer(&mut counter, result).expect("response JSON");
    counter.0 <= local_socket::MAX_FRAME
}

fn response_frame(result: Result<Value>) -> Vec<u8> {
    let mut value = match result {
        Ok(result) => json!({"ok":true,"result":result}),
        Err(error) => json!({"ok":false,"error":error}),
    };
    let mut counter = CountBytes(1); // The final newline is part of the frame limit.
    serde_json::to_writer(&mut counter, &value).expect("JSON response");
    if counter.0 > local_socket::MAX_FRAME {
        value = json!({"ok":false,"error":failure(
            "response_too_large",
            "The response exceeds the 1 MiB JSON-line limit. The operation may have completed; do not retry mutations.",
        )});
    }
    let mut frame = serde_json::to_vec(&value).expect("JSON response");
    frame.push(b'\n');
    frame
}

struct State {
    attachments: AttachmentRegistry<Value, Patch>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            attachments: AttachmentRegistry::new(NonZeroUsize::new(64).unwrap()),
        }
    }
}
impl State {
    fn publish(&mut self, id: SessionId, snapshot: &Value) -> Result<()> {
        let Some(previous) = self.attachments.state(id) else {
            return Err(failure("missing_session", "The session was terminated."));
        };
        if previous != snapshot {
            let set = snapshot
                .as_object()
                .expect("snapshot object")
                .iter()
                .filter(|(key, value)| previous.get(*key) != Some(*value))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            let remove = previous
                .as_object()
                .expect("snapshot object")
                .keys()
                .filter(|key| snapshot.get(*key).is_none())
                .cloned()
                .collect();
            let mut patch = Patch {
                set,
                remove,
                bytes: 0,
            };
            let mut counter = CountBytes(0);
            serde_json::to_writer(&mut counter, &patch).expect("snapshot patch JSON");
            patch.bytes = counter.0;
            self.attachments
                .publish(id, snapshot.clone(), patch)
                .map_err(attachment_error)?;
            self.attachments
                .limit_history(id, 8 * 1024 * 1024, |patch| patch.bytes)
                .map_err(attachment_error)?;
        }
        Ok(())
    }

    fn sync(&self, attached: &Attachment, cursor: Option<SyncCursor>) -> Result<Value> {
        let sync = self
            .attachments
            .sync(attached, cursor)
            .map_err(attachment_error)?;
        if fits_response(&sync) {
            return Ok(serde_json::to_value(sync).expect("state sync JSON"));
        }
        let full = self
            .attachments
            .sync(attached, None)
            .map_err(attachment_error)?;
        if !fits_response(&full) {
            return Err(failure(
                "response_too_large",
                "The full sync snapshot exceeds the 1 MiB JSON-line limit. No cursor or partial state was returned.",
            ));
        }
        Ok(serde_json::to_value(full).expect("full state sync JSON"))
    }
}

struct Attached {
    handle: Attachment,
    writer: Option<WriterLease>,
}
struct Host {
    client: Client,
    state: Mutex<State>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionArgument {
    session: SessionId,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncArgument {
    #[serde(default)]
    cursor: Option<SyncCursor>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArguments {}
fn no_arguments(arguments: Value) -> Result<()> {
    serde_json::from_value::<NoArguments>(arguments)
        .map(|_| ())
        .map_err(|error| failure("invalid_input", error))
}
fn release(state: &mut State, attached: &mut Option<Attached>) {
    if let Some(attached) = attached.take() {
        let _ = state.attachments.disconnect(&attached.handle);
    }
}

impl Host {
    async fn call(
        &self,
        attached: &mut Option<Attached>,
        call: BatchCall,
        cancellation: CancellationToken,
    ) -> Result<Value> {
        let mut state = self.state.lock().await;
        let BatchCall {
            tool,
            mut arguments,
        } = call;
        match tool.as_str() {
            "list" => {
                no_arguments(arguments)?;
                let sessions: Vec<_> = state.attachments.sessions().map(|id| {
                    let writer = state.attachments.writer(id);
                    let input_owner = attached.as_ref().and_then(|attached| attached.writer).is_some_and(|lease| Some(lease) == writer);
                    json!({"session":{"id":id},"input_owned":writer.is_some(),"input_owner":input_owner})
                }).collect();
                return Ok(json!({"sessions":sessions}));
            }
            "attach" => {
                let argument: SessionArgument = serde_json::from_value(arguments)
                    .map_err(|error| failure("invalid_input", error))?;
                if state.attachments.state(argument.session).is_none() {
                    return Err(failure(
                        "missing_session",
                        "Attach requires an existing session UUID from spawn or list.",
                    ));
                }
                let snapshot = self
                    .client
                    .call(
                        Surface::Cli,
                        "observe",
                        json!({"session":argument.session}),
                        CancellationToken::new(),
                    )
                    .await?;
                state.publish(argument.session, &snapshot)?;
                if attached
                    .as_ref()
                    .is_none_or(|attached| attached.handle.session_id() != argument.session)
                {
                    release(&mut state, attached);
                    let handle = state
                        .attachments
                        .attach(argument.session)
                        .map_err(attachment_error)?;
                    *attached = Some(Attached {
                        handle,
                        writer: None,
                    });
                }
                return Ok(snapshot);
            }
            "detach" => {
                no_arguments(arguments)?;
                let id = attached
                    .as_ref()
                    .map(|attached| attached.handle.session_id());
                release(&mut state, attached);
                return Ok(json!({"session_id":id}));
            }
            "claim" | "release" => {
                no_arguments(arguments)?;
                let attached = attached.as_mut().ok_or_else(|| {
                    failure("not_attached", "Attach a session before claiming input.")
                })?;
                if tool == "claim" {
                    attached.writer = Some(
                        state
                            .attachments
                            .claim_writer(&attached.handle)
                            .map_err(attachment_error)?,
                    );
                } else if let Some(writer) = attached.writer.take() {
                    state
                        .attachments
                        .release_writer(&writer)
                        .map_err(attachment_error)?;
                } else if state
                    .attachments
                    .writer(attached.handle.session_id())
                    .is_some()
                {
                    return Err(failure(
                        "input_owned",
                        "Another connection owns input for this session.",
                    ));
                }
                return Ok(
                    json!({"session_id":attached.handle.session_id(),"input_owner":tool == "claim"}),
                );
            }
            "spawn" => {
                // Finish accepted mutations even after disconnect; never lose a spawned child.
                let snapshot = self
                    .client
                    .call(Surface::Cli, &tool, arguments, CancellationToken::new())
                    .await?;
                let id: SessionId = serde_json::from_value(snapshot["session"]["id"].clone())
                    .expect("engine session UUID");
                release(&mut state, attached);
                state.attachments.insert(id, snapshot.clone());
                let handle = state.attachments.attach(id).map_err(attachment_error)?;
                *attached = Some(Attached {
                    handle,
                    writer: None,
                });
                return Ok(snapshot);
            }
            "delivery" => {
                return self
                    .client
                    .call(Surface::Cli, &tool, arguments, cancellation)
                    .await;
            }
            "sync" => {
                let argument: SyncArgument = serde_json::from_value(arguments)
                    .map_err(|error| failure("invalid_input", error))?;
                let attached = attached
                    .as_ref()
                    .ok_or_else(|| failure("not_attached", "Spawn or attach a session first."))?;
                let id = state
                    .attachments
                    .validate(&attached.handle)
                    .map_err(attachment_error)?;
                let snapshot = self
                    .client
                    .call(Surface::Cli, "observe", json!({"session":id}), cancellation)
                    .await?;
                state.publish(id, &snapshot)?;
                return state.sync(&attached.handle, argument.cursor);
            }
            "observe" | "capture" | "wait" | "send" | "interact" | "resize" | "terminate" => {}
            _ => {
                return Err(failure(
                    "invalid_tool",
                    "Expected a CLI-projected terminal tool or list, attach, detach, claim, release, sync.",
                ));
            }
        }
        let current = attached
            .as_ref()
            .ok_or_else(|| failure("not_attached", "Spawn or attach a session first."))?;
        let id = state
            .attachments
            .validate(&current.handle)
            .map_err(attachment_error)?;
        let object = arguments
            .as_object_mut()
            .ok_or_else(|| failure("invalid_input", "Arguments must be an object."))?;
        if let Some(requested) = object.get("session") {
            if requested != &json!(id) && requested != "latest" {
                return Err(failure(
                    "not_attached",
                    "The requested session is not attached to this connection.",
                ));
            }
        }
        object.insert("session".into(), json!(id));
        if matches!(tool.as_str(), "send" | "interact" | "resize" | "terminate") {
            let lease = current.writer.as_ref().ok_or_else(|| {
                failure(
                    "input_required",
                    "Claim input before send, interact, resize, or terminate.",
                )
            })?;
            state
                .attachments
                .validate_writer(lease)
                .map_err(attachment_error)?;
        }
        if matches!(tool.as_str(), "wait" | "interact" | "capture") {
            // Pending work cannot block observer access or disconnect cancellation.
            drop(state);
            return self
                .client
                .call(Surface::Cli, &tool, arguments, cancellation)
                .await;
        }
        let result = self
            .client
            .call(Surface::Cli, &tool, arguments, CancellationToken::new())
            .await?;
        if tool == "terminate" {
            state.attachments.remove(id);
            *attached = None;
        } else if matches!(tool.as_str(), "observe" | "resize") {
            state.publish(id, &result)?;
        }
        Ok(result)
    }
}

struct RequestFrame {
    frame: Vec<u8>,
    _bytes: OwnedSemaphorePermit,
}

async fn read_requests(
    mut reader: impl AsyncBufRead + Unpin,
    sender: mpsc::Sender<RequestFrame>,
    budget: Arc<Semaphore>,
    disconnected: CancellationToken,
    request_timeout: Duration,
) {
    loop {
        // Keep idle clients connected; start the deadline only after the first byte.
        let ready = tokio::select! {
            _ = disconnected.cancelled() => break,
            available = reader.fill_buf() => matches!(available, Ok(bytes) if !bytes.is_empty()),
        };
        if !ready {
            break;
        }
        let frame = tokio::select! {
            _ = disconnected.cancelled() => break,
            frame = timeout(request_timeout, local_socket::read_frame(&mut reader)) => match frame {
                Ok(Ok(Some(frame))) => frame,
                _ => break,
            },
        };
        // Never wait for queue space: keep reading through to EOF behind pending work.
        let Ok(bytes) = budget.clone().try_acquire_many_owned(frame.len() as u32) else {
            break;
        };
        if sender
            .try_send(RequestFrame {
                frame,
                _bytes: bytes,
            })
            .is_err()
        {
            break;
        }
    }
    disconnected.cancel();
}

async fn write_reply(
    host: &Host,
    attached: &mut Option<Attached>,
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &[u8],
    cancellation: &CancellationToken,
    shutdown: &CancellationToken,
    reply_timeout: Duration,
) -> bool {
    let write = timeout(reply_timeout, writer.write_all(frame));
    tokio::pin!(write);
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => return false,
        _ = cancellation.cancelled() => {
            // A peer may stop requests but still read its cancellation receipt.
            // Revoke ownership now, without waiting for its receive buffer.
            release(&mut *host.state.lock().await, attached);
        }
        result = &mut write => return matches!(result, Ok(Ok(()))),
    }
    // Resume the same write future: restarting write_all could duplicate a prefix.
    tokio::select! {
        _ = shutdown.cancelled() => false,
        result = write => matches!(result, Ok(Ok(()))),
    }
}

async fn connection(
    host: Arc<Host>,
    stream: UnixStream,
    shutdown: CancellationToken,
    budget: Arc<Semaphore>,
    slot: OwnedSemaphorePermit,
) {
    let cancellation = shutdown.child_token();
    let (reader, mut writer) = stream.into_split();
    let (sender, mut receiver) = mpsc::channel(16);
    let reader = tokio::spawn(read_requests(
        BufReader::new(reader),
        sender,
        budget,
        cancellation.clone(),
        REQUEST_TIMEOUT,
    ));
    let mut attached = None;
    loop {
        let RequestFrame { frame, _bytes } = tokio::select! {
            biased;
            _ = cancellation.cancelled() => break,
            frame = receiver.recv() => match frame { Some(frame) => frame, None => break },
        };
        let call = serde_json::from_slice::<BatchCall>(&frame);
        drop(frame);
        let result = match call {
            Ok(call) => host.call(&mut attached, call, cancellation.clone()).await,
            Err(error) => Err(failure("invalid_input", error)),
        };
        drop(_bytes);
        let frame = response_frame(result);
        if !write_reply(
            &host,
            &mut attached,
            &mut writer,
            &frame,
            &cancellation,
            &shutdown,
            REPLY_TIMEOUT,
        )
        .await
        {
            break;
        }
    }
    cancellation.cancel();
    reader.abort();
    let _ = reader.await;
    release(&mut *host.state.lock().await, &mut attached);
    drop(receiver);
    // Return admission before closing the reply side, so EOF permits reconnection.
    drop(slot);
}

pub async fn serve(
    client: Client,
    path: &Path,
    cancellation: CancellationToken,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let (listener, _socket) = SocketGuard::bind(path)?;
    let host = Arc::new(Host {
        client,
        state: Mutex::new(State::default()),
    });
    let mut clients = JoinSet::new();
    let budget = Arc::new(Semaphore::new(MAX_QUEUED_BYTES));
    let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
    println!("{}", json!({"ready":true,"socket":path}));
    let result = loop {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => break Ok(()),
            result = clients.join_next(), if !clients.is_empty() => { let _ = result; }
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    if local_socket::check_peer(&stream).is_err() { continue; }
                    let Ok(slot) = slots.clone().try_acquire_owned() else { continue; };
                    clients.spawn(connection(host.clone(), stream, cancellation.clone(), budget.clone(), slot));
                }
                Err(error) => break Err(error),
            },
        }
    };
    cancellation.cancel();
    drop(listener);
    while clients.join_next().await.is_some() {}
    drop(host); // The last Client joins the owner and cleans up all owned PTY children.
    result.map_err(Into::into)
}

#[cfg(test)]
mod tests;
