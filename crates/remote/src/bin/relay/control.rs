//! One owner serializes changes. The journal fences interrupted changes across restarts.
use super::{DEADLINE, LIMIT, LiveRelay, Result, state, tls};
use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    time::timeout,
};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Change {
    pub expected: String,
    pub release: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub(super) enum Request {
    Status,
    Prepare(Change),
    Apply(Change),
    Rollback(Change),
    Quarantine(Change),
}

async fn send(stream: &mut UnixStream, message: &impl Serialize) -> Result<()> {
    let mut data = serde_json::to_vec(message)?;
    data.push(b'\n');
    ensure!(data.len() <= LIMIT, "relay control message too large");
    stream.write_all(&data).await?;
    Ok(())
}

async fn receive<T: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> Result<T> {
    let mut line = Vec::new();
    BufReader::new(stream)
        .take(LIMIT as u64 + 1)
        .read_until(b'\n', &mut line)
        .await?;
    ensure!(
        line.len() <= LIMIT && line.last() == Some(&b'\n'),
        "invalid relay control frame"
    );
    Ok(serde_json::from_slice(&line)?)
}

pub(super) async fn call(state: &Path, command: Request) -> Result<Value> {
    // A failed rotation may need a second reload and probe before replying.
    timeout(DEADLINE * 6, async {
        let mut stream = UnixStream::connect(state.join("control.sock"))
            .await
            .context("cannot connect to the local relay supervisor")?;
        send(&mut stream, &command).await?;
        let response: Value = receive(&mut stream).await?;
        if let Some(error) = response.get("error").and_then(Value::as_str) {
            bail!("{error}");
        }
        Ok(response)
    })
    .await
    .context("relay control deadline exceeded")?
}

pub(super) async fn serve(state: &Path) -> Result<()> {
    let _lock = state::lock(state)?;
    state::ensure_clean(state)?;
    let id = state::current(state)?;
    state::preflight(&state::release(state, &id)?).await?;
    let socket = state.join("control.sock");
    match fs::remove_file(&socket) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut relay = LiveRelay::start(&state.join("current/relay.json")).await?;
    // Complete shutdown before acknowledging quarantine or an unconfirmed revocation.
    let mut stopped_reply = None;
    let result: Result<()> = async {
        health(state, &mut relay).await?;
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        println!("{}", json!({"ready": true, "release": id}));
        loop {
            let (mut stream, _) = tokio::select! {
                biased;
                _ = term.recv() => return Ok(()),
                _ = interrupt.recv() => return Ok(()),
                stopped = relay.wait() => return Ok(stopped?),
                connection = listener.accept() => connection?,
            };
            let response = match timeout(DEADLINE, receive(&mut stream)).await {
                Ok(Ok(request)) => handle(state, &mut relay, request).await,
                Ok(Err(error)) => Err(error),
                Err(_) => Err(anyhow::anyhow!("relay control read deadline exceeded")),
            }
            .unwrap_or_else(|error| json!({"error": format!("{error:#}")}));
            if state::ensure_clean(state).is_err() {
                stopped_reply = Some((stream, response));
                bail!("relay stopped; offline recovery required");
            }
            // Losing the operator connection cannot undo a completed change.
            let _ = timeout(DEADLINE, send(&mut stream, &response)).await;
        }
    }
    .await;
    let _ = fs::remove_file(socket);
    timeout(DEADLINE, relay.shutdown())
        .await
        .context("relay shutdown deadline exceeded")??;
    if let Some((mut stream, response)) = stopped_reply {
        let _ = timeout(DEADLINE, send(&mut stream, &response)).await;
    }
    result
}

async fn health(state: &Path, relay: &mut LiveRelay) -> Result<Value> {
    let id = state::current(state)?;
    tls::probe(&state::release(state, &id)?).await?;
    let health = relay.health();
    ensure!(health.running, "relay is not running");
    let mut result = serde_json::to_value(health)?;
    result["release"] = json!(id);
    result["healthy"] = json!(true);
    Ok(result)
}

async fn handle(state: &Path, relay: &mut LiveRelay, request: Request) -> Result<Value> {
    let change = match &request {
        Request::Status => return health(state, relay).await,
        Request::Prepare(change)
        | Request::Rollback(change)
        | Request::Apply(change)
        | Request::Quarantine(change) => change,
    };
    let Change { expected, release } = change;
    ensure!(
        state::current(state)? == *expected,
        "active relay release changed"
    );
    state::preflight(&state::release(state, release)?).await?;
    let old = state::config(state, expected)?;
    let new = state::config(state, release)?;
    ensure!(
        old.http_bind == new.http_bind && old.https_bind == new.https_bind,
        "listener changes require a separate relay instance"
    );
    match request {
        Request::Prepare(_) => return Ok(json!({"prepared": true})),
        Request::Rollback(_) => state::check_rollback(state, expected, release)?,
        Request::Quarantine(_) => {
            state::pending(state, expected, release)?;
            state::activate(state, release)?;
            return Ok(json!({"stopped": true, "recovery_required": true}));
        }
        Request::Apply(_) => {}
        Request::Status => unreachable!(),
    }
    state::pending(state, expected, release)?;
    let result = match switch(state, relay, release).await {
        Ok(status) => {
            state::remember(state, expected)?;
            Ok(status)
        }
        Err(error) if !old.approved.is_subset(&new.approved) => {
            return Err(error.context("revocation failed; relay stopped for offline recovery"));
        }
        Err(error) => {
            switch(state, relay, expected)
                .await
                .context("deployment and restoration failed; offline recovery required")?;
            Err(error.context("deployment failed; previous configuration restored"))
        }
    };
    state::clear_pending(state)?;
    result
}

async fn switch(state: &Path, relay: &mut LiveRelay, id: &str) -> Result<Value> {
    let generation = relay.health().generation;
    state::activate(state, id)?;
    let report = timeout(DEADLINE, relay.reload())
        .await
        .context("relay reload deadline exceeded")??;
    ensure!(
        report.generation == generation + 1,
        "relay did not acknowledge the new generation"
    );
    let mut status = health(state, relay).await?;
    status["reconnect_required"] = json!(report.reconnect_required);
    Ok(status)
}
