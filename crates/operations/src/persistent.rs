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
//! The default policy admits 64 clients and 8 MiB of queued/in-flight request
//! frames, with at most 16 queued requests per client. Overload closes a connection.
//! Idle connections have no deadline. By default, started request lines have
//! 60 seconds to finish and replies have 5 seconds, including cancellation receipts.
//! Hosts can select validated limits with [`PersistentServiceConfig`].
//! Disconnect releases input ownership before waiting for reply delivery.

pub mod contract;

mod config;
mod dispatch;
mod framing;
mod state;
mod transport;

pub use config::PersistentServiceConfig;

use crate::{
    Client,
    contract::Failure,
    local_socket::{self, SocketGuard},
};
use contract::SocketContract;
use dispatch::Host;
use serde_json::json;
use state::State;
use std::{path::Path, sync::Arc};
use tokio::{
    sync::{Mutex, Semaphore},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use transport::connection;

type Result<T, E = Failure> = std::result::Result<T, E>;

fn failure(code: &str, message: impl ToString) -> Failure {
    Failure {
        code: code.into(),
        message: message.to_string(),
    }
}

pub async fn serve(
    client: Client,
    path: &Path,
    cancellation: CancellationToken,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    serve_with_config(
        client,
        path,
        cancellation,
        PersistentServiceConfig::default(),
    )
    .await
}

/// Serve with trusted host limits, validated before socket creation.
pub async fn serve_with_config(
    client: Client,
    path: &Path,
    cancellation: CancellationToken,
    config: PersistentServiceConfig,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    config.validate()?;
    SocketContract::try_registry().map_err(|error| Failure::from(error.clone()))?;
    let (listener, _socket) = SocketGuard::bind(path)?;
    let host = Arc::new(Host {
        client,
        state: Mutex::new(State::default()),
        config,
    });
    let mut clients = JoinSet::new();
    let budget = Arc::new(Semaphore::new(config.max_queued_bytes));
    let slots = Arc::new(Semaphore::new(config.max_clients));
    println!(
        "{}",
        json!({"ready":true,"socket":path,"configuration":config})
    );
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
