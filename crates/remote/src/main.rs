//! Operator-owned launch policy. Peers cannot choose new processes or file roots.
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use terminal_engine::{SessionOptions, document};
use terminal_engine_remote::{
    Access, EndpointId, Files, Host, Launch, Network, RelayUrl, Server, generate_key, read_key,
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
    let files = config
        .files
        .map(|share| Files::new(share.root, share.max_bytes))
        .transpose()?;
    let mut launches = Vec::new();
    for argv in config.commands {
        let (program, args) = argv.split_first().ok_or("empty command")?;
        let mut command = Command::new(program);
        command.args(args);
        launches.push(Launch {
            command,
            options: SessionOptions {
                event_retention: Some(256),
                scrollback_max_bytes: Some(8 << 20),
                image_storage_limit: 4 << 20,
                ..Default::default()
            },
            history: config.history.then(document::Options::default),
        });
    }
    let network = Network {
        secret,
        relays: config.relays.clone(),
    };
    let server = Server::bind(network, Host::new(launches)?, config.peers, files).await?;
    let mut addr = server.addr();
    for relay in config.relays {
        addr = addr.with_relay_url(relay);
    }
    println!("{}", serde_json::to_string(&addr)?);
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! { result=tokio::signal::ctrl_c()=>result?, _=terminate.recv()=>{} }
    server.shutdown().await;
    Ok(())
}
