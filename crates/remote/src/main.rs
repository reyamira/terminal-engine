//! Operator-owned launch policy. Peers cannot choose new processes or file roots.
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};
use terminal_engine_remote::{
    Access, Capture, EndpointId, Files, Host, Network, RelayUrl, Server, generate_key, read_key,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    key: PathBuf,
    peers: HashMap<EndpointId, Access>,
    #[serde(default)]
    relays: Vec<RelayUrl>,
    commands: Vec<Vec<String>>,
    #[serde(default)]
    history: bool,
    #[cfg(feature = "history-store")]
    history_store: Option<PathBuf>,
    /// Private receipt metadata only. Input and physical-key text are never stored.
    #[cfg(feature = "delivery-store")]
    delivery_store: Option<PathBuf>,
    #[cfg(feature = "delivery-store")]
    delivery_max_records: Option<std::num::NonZeroUsize>,
    #[cfg(feature = "delivery-store")]
    delivery_max_age_seconds: Option<u64>,
    #[serde(default)]
    recording: bool,
    files: Option<Share>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Share {
    root: PathBuf,
    max_bytes: u64,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let usage = "usage: terminal-engine-remote keygen KEY_FILE | serve HOST.json";
    let [mode, path] = args.as_slice() else {
        return Err(usage.into());
    };
    if mode == "keygen" {
        println!("{}", generate_key(Path::new(path))?);
        return Ok(());
    }
    if mode != "serve" {
        return Err(usage.into());
    }
    let config: Config = serde_json::from_slice(&fs::read(path)?)?;
    if config.peers.is_empty() || config.commands.is_empty() {
        return Err("configure at least one peer and one command".into());
    }
    let secret = read_key(&config.key)?;
    #[cfg(feature = "delivery-store")]
    if let (Some(store), Some(share)) = (&config.delivery_store, &config.files) {
        let parent = store
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if parent
            .canonicalize()?
            .starts_with(share.root.canonicalize()?)
        {
            return Err("delivery_store must be outside the shared file root".into());
        }
    }
    #[cfg(feature = "delivery-store")]
    let delivery_store = config
        .delivery_store
        .map(|path| {
            let mut options = terminal_engine_remote::delivery::Options::default();
            if let Some(limit) = config.delivery_max_records {
                options.max_records = limit;
            }
            if let Some(seconds) = config.delivery_max_age_seconds {
                options.max_age = std::time::Duration::from_secs(seconds);
            }
            terminal_engine_remote::delivery::Store::open(path, options)
        })
        .transpose()?;
    #[cfg(feature = "history-store")]
    if let (Some(store), Some(share)) = (&config.history_store, &config.files) {
        let parent = store
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if parent
            .canonicalize()?
            .starts_with(share.root.canonicalize()?)
        {
            return Err("history_store must be outside the shared file root".into());
        }
    }
    let files = config
        .files
        .map(|share| Files::new(share.root, share.max_bytes))
        .transpose()?;
    let capture = Capture {
        history: config.history,
        recording: config.recording,
    };
    #[cfg(feature = "history-store")]
    let archive = config
        .history_store
        .map(|path| {
            if !capture.history {
                return Err(terminal_engine::Error::from(
                    "history_store requires history: true",
                ));
            }
            terminal_engine::document::Archive::open(path, Default::default())
        })
        .transpose()?;
    #[cfg(all(feature = "history-store", feature = "delivery-store"))]
    let host = match (&archive, &delivery_store) {
        (Some(archive), Some(store)) => Host::with_archive_and_delivery(
            capture.launches(&config.commands)?,
            capture.recording,
            archive.clone(),
            store.clone(),
        )?,
        (Some(archive), None) => Host::with_archive(
            capture.launches(&config.commands)?,
            capture.recording,
            archive.clone(),
        )?,
        (None, Some(store)) => Host::with_delivery(
            capture.launches(&config.commands)?,
            capture.recording,
            store.clone(),
        )?,
        (None, None) => Host::from_commands(&config.commands, capture)?,
    };
    #[cfg(all(feature = "history-store", not(feature = "delivery-store")))]
    let host = if let Some(store) = &archive {
        Host::with_archive(
            capture.launches(&config.commands)?,
            capture.recording,
            store.clone(),
        )?
    } else {
        Host::from_commands(&config.commands, capture)?
    };
    #[cfg(all(not(feature = "history-store"), feature = "delivery-store"))]
    let host = if let Some(store) = &delivery_store {
        Host::with_delivery(
            capture.launches(&config.commands)?,
            capture.recording,
            store.clone(),
        )?
    } else {
        Host::from_commands(&config.commands, capture)?
    };
    #[cfg(not(any(feature = "history-store", feature = "delivery-store")))]
    let host = Host::from_commands(&config.commands, capture)?;
    let network = Network {
        secret,
        relays: config.relays.clone(),
    };
    let server = Server::bind(network, host, config.peers, files).await?;
    let mut addr = server.addr();
    for relay in config.relays {
        addr = addr.with_relay_url(relay);
    }
    println!("{}", serde_json::to_string(&addr)?);
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! { result=tokio::signal::ctrl_c()=>result?, _=terminate.recv()=>{} }
    server.shutdown().await;
    #[cfg(feature = "delivery-store")]
    if let Some(store) = delivery_store {
        store.flush()?;
    }
    #[cfg(feature = "history-store")]
    if let Some(store) = archive {
        store.flush()?;
    }
    Ok(())
}
