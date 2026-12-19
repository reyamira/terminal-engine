//! Explicit, identity-pinned transport for the unchanged loopback browser gateway.
#[path = "iroh/tunnel.rs"]
mod tunnel;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::{net::SocketAddr, path::PathBuf};
use terminal_engine_remote::{EndpointAddr, EndpointId, Network, RelayUrl, generate_key, read_key};
use tokio::net::TcpListener;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostConfig {
    key: PathBuf,
    peer: EndpointId,
    gateway: SocketAddr,
    #[serde(default)]
    relays: Vec<RelayUrl>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompanionConfig {
    key: PathBuf,
    host: EndpointAddr,
    listen: SocketAddr,
    #[serde(default)]
    relays: Vec<RelayUrl>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let [mode, path] = args.as_slice() else {
        bail!(
            "usage: terminal-engine-browser-iroh keygen KEY_FILE | serve HOST.json | connect COMPANION.json"
        );
    };
    if mode == "keygen" {
        println!("{}", generate_key(std::path::Path::new(path))?);
        return Ok(());
    }
    let bytes = std::fs::read(path).context("read tunnel configuration")?;
    if mode == "serve" {
        let config: HostConfig = serde_json::from_slice(&bytes)?;
        tunnel::validate_loopback(config.gateway)?;
        let endpoint = Network {
            secret: read_key(&config.key)?,
            relays: config.relays.clone(),
        }
        .bind_protocol(tunnel::ALPN)
        .await?;
        let mut address = endpoint.addr();
        for relay in config.relays {
            address = address.with_relay_url(relay);
        }
        println!("{}", serde_json::to_string(&address)?);
        let result = tokio::select! {
            result = tunnel::serve(&endpoint, config.peer, config.gateway) => result,
            result = shutdown() => result,
        };
        endpoint.close().await;
        result
    } else if mode == "connect" {
        let config: CompanionConfig = serde_json::from_slice(&bytes)?;
        tunnel::validate_companion(config.listen)?;
        anyhow::ensure!(
            !config.host.is_empty(),
            "host needs an explicit direct address or configured relay"
        );
        let listener = TcpListener::bind(config.listen).await?;
        let endpoint = Network {
            secret: read_key(&config.key)?,
            relays: config.relays,
        }
        .bind_protocol(tunnel::ALPN)
        .await?;
        println!("http://127.0.0.1:{}/live.html", config.listen.port());
        let result = tokio::select! {
            result = tunnel::companion(&endpoint, config.host, listener) => result,
            result = shutdown() => result,
        };
        endpoint.close().await;
        result
    } else {
        bail!("expected keygen, serve, or connect");
    }
}

async fn shutdown() -> Result<()> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result?,
        _ = terminate.recv() => {},
    }
    Ok(())
}
