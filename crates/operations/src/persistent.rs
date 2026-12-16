use crate::{
    Client,
    contract::Failure,
    local_socket::{self, SocketGuard},
};
use opcon::Surface;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{Mutex, mpsc},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

type Result<T, E = Failure> = std::result::Result<T, E>;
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

#[derive(Default)]
struct State {
    sessions: BTreeMap<String, Option<u64>>,
}

struct Host {
    client: Client,
    state: Mutex<State>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionArgument {
    session: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArguments {}

fn no_arguments(arguments: Value) -> Result<()> {
    serde_json::from_value::<NoArguments>(arguments)
        .map(|_| ())
        .map_err(|error| failure("invalid_input", error))
}

impl Host {
    async fn call(
        &self,
        connection: u64,
        attached: &mut Option<String>,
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
                let mut sessions = Vec::with_capacity(state.sessions.len());
                for (id, owner) in &state.sessions {
                    sessions.push(json!({"session":{"id":id},"input_owned":owner.is_some(),"input_owner":*owner == Some(connection)}));
                }
                return Ok(json!({"sessions":sessions}));
            }
            "attach" => {
                let argument: SessionArgument = serde_json::from_value(arguments)
                    .map_err(|error| failure("invalid_input", error))?;
                if !state.sessions.contains_key(&argument.session) {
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
                if attached.as_ref() != Some(&argument.session) {
                    release(&mut state, connection, attached.as_deref());
                }
                *attached = Some(argument.session);
                return Ok(snapshot);
            }
            "detach" => {
                no_arguments(arguments)?;
                release(&mut state, connection, attached.as_deref());
                return Ok(json!({"session_id":attached.take()}));
            }
            "claim" | "release" => {
                no_arguments(arguments)?;
                let id = attached.as_ref().ok_or_else(|| {
                    failure("not_attached", "Attach a session before claiming input.")
                })?;
                let owner = state.sessions.get_mut(id).ok_or_else(|| {
                    failure("missing_session", "The attached session was terminated.")
                })?;
                if owner.is_some() && *owner != Some(connection) {
                    return Err(failure(
                        "input_owned",
                        "Another connection owns input for this session.",
                    ));
                }
                *owner = (tool == "claim").then_some(connection);
                return Ok(json!({"session_id":id,"input_owner":tool == "claim"}));
            }
            "spawn" => {
                // Complete mutations even after disconnect so the session registry cannot lose a spawned child.
                let snapshot = self
                    .client
                    .call(Surface::Cli, &tool, arguments, CancellationToken::new())
                    .await?;
                let id = snapshot["session"]["id"]
                    .as_str()
                    .expect("engine session UUID")
                    .to_owned();
                release(&mut state, connection, attached.as_deref());
                state.sessions.insert(id.clone(), None);
                *attached = Some(id);
                return Ok(snapshot);
            }
            "delivery" => {
                // Receipt queries need no input lease and do not select a session.
                return self
                    .client
                    .call(Surface::Cli, &tool, arguments, cancellation)
                    .await;
            }
            "observe" | "capture" | "wait" | "send" | "interact" | "resize" | "terminate" => {}
            _ => {
                return Err(failure(
                    "invalid_tool",
                    "Expected a CLI-projected terminal tool or list, attach, detach, claim, release.",
                ));
            }
        }
        let id = attached
            .as_ref()
            .ok_or_else(|| failure("not_attached", "Spawn or attach a session first."))?;
        let object = arguments
            .as_object_mut()
            .ok_or_else(|| failure("invalid_input", "Arguments must be an object."))?;
        if let Some(requested) = object.get("session") {
            if requested != id && requested != "latest" {
                return Err(failure(
                    "not_attached",
                    "The requested session is not attached to this connection.",
                ));
            }
        }
        object.insert("session".into(), json!(id));
        let owner = state
            .sessions
            .get(id)
            .ok_or_else(|| failure("missing_session", "The attached session was terminated."))?;
        if matches!(tool.as_str(), "send" | "interact" | "resize" | "terminate")
            && *owner != Some(connection)
        {
            return Err(failure(
                "input_required",
                "Claim input before send, interact, resize, or terminate.",
            ));
        }
        if matches!(tool.as_str(), "wait" | "interact" | "capture") {
            // Pending work never holds the lease/mutation lock. Disconnect cancels future input.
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
            state.sessions.remove(id);
            *attached = None;
        }
        Ok(result)
    }
}

fn release(state: &mut State, connection: u64, attached: Option<&str>) {
    if let Some(owner) = attached.and_then(|id| state.sessions.get_mut(id))
        && *owner == Some(connection)
    {
        *owner = None;
    }
}

async fn connection(host: Arc<Host>, id: u64, stream: UnixStream, shutdown: CancellationToken) {
    let cancellation = shutdown.child_token();
    let (reader, mut writer) = stream.into_split();
    let (sender, mut receiver) = mpsc::channel(16);
    let disconnected = cancellation.clone();
    let reader = tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        loop {
            let frame = tokio::select! {
                _ = disconnected.cancelled() => break,
                frame = local_socket::read_frame(&mut reader) => match frame { Ok(Some(frame)) => frame, _ => break },
            };
            // Close an overloaded connection instead of blocking EOF detection behind a pending wait.
            if sender.try_send(frame).is_err() {
                break;
            }
        }
        disconnected.cancel();
    });
    let mut attached = None;
    loop {
        let frame = tokio::select! {
            biased;
            _ = cancellation.cancelled() => break,
            frame = receiver.recv() => match frame { Some(frame) => frame, None => break },
        };
        let result = match serde_json::from_slice::<BatchCall>(&frame) {
            Ok(call) => {
                host.call(id, &mut attached, call, cancellation.clone())
                    .await
            }
            Err(error) => Err(failure("invalid_input", error)),
        };
        let value = match result {
            Ok(result) => json!({"ok":true,"result":result}),
            Err(error) => json!({"ok":false,"error":error}),
        };
        let mut frame = serde_json::to_vec(&value).expect("JSON response");
        frame.push(b'\n');
        if tokio::select! { _ = shutdown.cancelled() => true, result = writer.write_all(&frame) => result.is_err() }
        {
            break;
        }
    }
    cancellation.cancel();
    reader.abort();
    let _ = reader.await;
    release(&mut *host.state.lock().await, id, attached.as_deref());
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
    let mut next_id = 0;
    println!("{}", json!({"ready":true,"socket":path}));
    let result = loop {
        tokio::select! {
            _ = cancellation.cancelled() => break Ok(()),
            result = clients.join_next(), if !clients.is_empty() => { let _ = result; }
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    if local_socket::check_peer(&stream).is_err() { continue; }
                    next_id += 1;
                    clients.spawn(connection(host.clone(), next_id, stream, cancellation.clone()));
                }
                Err(error) => break Err(error),
            },
        }
    };
    cancellation.cancel();
    drop(listener);
    while clients.join_next().await.is_some() {}
    drop(host); // The last Client joins the engine owner and cleans up every owned PTY child.
    result.map_err(Into::into)
}
