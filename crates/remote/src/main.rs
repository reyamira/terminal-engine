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
    #[serde(default)]
    server: terminal_engine_remote::ServerConfig,
    #[serde(default)]
    report_config: bool,
    #[serde(default)]
    owner: terminal_engine::automation::owner::OwnerConfig,
    history_output_bytes: Option<usize>,
    recording_limits: Option<terminal_engine::recording::RetentionLimits>,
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
    config.server.validate()?;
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
    let mut host_config = terminal_engine_remote::HostConfig::default();
    host_config.owner = config.owner;
    host_config.recording = capture.recording;
    if let Some(bytes) = config.history_output_bytes {
        host_config.history_output_bytes = bytes;
    }
    if let Some(limits) = config.recording_limits {
        host_config.recording_limits = limits;
    }
    #[cfg(feature = "history-store")]
    {
        host_config.archive = archive.clone();
    }
    #[cfg(feature = "delivery-store")]
    {
        host_config.delivery_store = delivery_store.clone();
    }
    let effective_host = config.report_config.then(|| {
        serde_json::json!({
            "owner": host_config.owner,
            "recording": host_config.recording,
            "recording_limits": host_config.recording_limits,
            "history_output_bytes": host_config.history_output_bytes,
        })
    });
    let host = Host::with_config(capture.launches(&config.commands)?, host_config)?;
    let network = Network {
        secret,
        relays: config.relays.clone(),
    };
    let server =
        Server::bind_with_config(network, host, config.peers, files, config.server).await?;
    if let Some(host) = effective_host {
        eprintln!(
            "{}",
            serde_json::json!({ "server": server.config(), "host": host })
        );
    }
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
