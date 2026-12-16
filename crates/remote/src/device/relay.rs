//! Private TLS relay with an explicit, handshake-authenticated endpoint allowlist.
//! This is independent of device pairing: relay admission never grants engine access.

use std::{
    collections::BTreeSet,
    io::Cursor,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use iroh_relay::server::{
    Access, AccessControl, CertConfig, ClientRequest, RelayConfig, Server, ServerConfig, TlsConfig,
};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;

use crate::{EndpointId, Error, Result};

const MAX_FILE: usize = 1024 * 1024;
const MAX_KEYS: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub enabled: bool,
    /// HTTP serves the relay's captive-portal probe, not plaintext relay traffic.
    pub http_bind: SocketAddr,
    pub https_bind: SocketAddr,
    /// PEM files; relative paths resolve beside the JSON configuration.
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    /// Admission is deny-by-default. Empty lists are valid and admit nobody.
    pub approved: BTreeSet<EndpointId>,
}

#[derive(Debug, Clone)]
pub struct Approved {
    keys: BTreeSet<EndpointId>,
}

impl Approved {
    pub fn new(keys: BTreeSet<EndpointId>) -> Result<Self> {
        if keys.len() > MAX_KEYS {
            return Err(Error::Invalid("too many approved relay endpoints".into()));
        }
        Ok(Self { keys })
    }
}

impl AccessControl for Approved {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        // Iroh verifies possession of this key before calling the hook. Never
        // authorize with HTTP headers, bearer tokens, or a query parameter.
        if self.keys.contains(&request.endpoint_id()) {
            Access::Allow
        } else {
            Access::Deny {
                reason: Some("endpoint is not approved".into()),
            }
        }
    }
}

impl Config {
    /// Starts an embedded relay. The caller owns shutdown and observes `join`.
    pub async fn spawn(&self, directory: &Path) -> Result<Server> {
        if !self.enabled {
            return Err(Error::Denied);
        }
        let access = Approved::new(self.approved.clone())?;
        let cert = read_bounded(&directory.join(&self.certificate), false).await?;
        let key = read_bounded(&directory.join(&self.private_key), true).await?;
        let certificates =
            rustls_pemfile::certs(&mut Cursor::new(cert)).collect::<std::io::Result<Vec<_>>>()?;
        let private_key = rustls_pemfile::private_key(&mut Cursor::new(key))?
            .ok_or_else(|| Error::Invalid("relay TLS private key is missing".into()))?;
        if certificates.is_empty() {
            return Err(Error::Invalid("relay TLS certificate is missing".into()));
        }
        let tls = rustls::ServerConfig::builder_with_provider(iroh_relay::tls::default_provider())
            .with_safe_default_protocol_versions()
            .map_err(relay_error)?
            .with_no_client_auth()
            .with_single_cert(certificates, private_key)
            .map_err(relay_error)?;
        let mut relay = RelayConfig::new(self.http_bind);
        relay.tls = Some(TlsConfig::new(
            self.https_bind,
            CertConfig::Manual { server_config: tls },
        ));
        relay.access = Arc::new(access);
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        Server::spawn(config).await.map_err(relay_error)
    }
}

/// Runs a standalone private relay until SIGINT, SIGTERM, or a server failure.
/// This function never starts unless the JSON configuration opts in explicitly.
pub async fn run(path: &Path) -> Result<()> {
    let bytes = read_bounded(path, false).await?;
    let config: Config = serde_json::from_slice(&bytes)
        .map_err(|err| Error::Invalid(format!("relay configuration: {err}")))?;
    let mut server = config
        .spawn(path.parent().unwrap_or(Path::new(".")))
        .await?;
    tokio::select! {
        result = server.join() => {
            result.map_err(relay_error)?.map_err(relay_error)
        }
        result = shutdown_signal() => {
            let stopped = server.shutdown().await.map_err(relay_error);
            result?;
            stopped
        }
    }
}

async fn read_bounded(path: &Path, private: bool) -> Result<Vec<u8>> {
    let file = tokio::fs::File::open(path).await?;
    let metadata = file.metadata().await?;
    if !metadata.is_file() || metadata.len() > MAX_FILE as u64 {
        return Err(Error::Invalid(
            "relay file must be a bounded regular file".into(),
        ));
    }
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(Error::Invalid(
                "relay private key must not permit group or other access".into(),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_FILE as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > MAX_FILE {
        return Err(Error::Invalid("relay file exceeds size limit".into()));
    }
    Ok(bytes)
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            signal = tokio::signal::ctrl_c() => signal?,
            _ = term.recv() => {},
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await?;
        Ok(())
    }
}

fn relay_error(error: impl std::fmt::Display) -> Error {
    Error::Remote(format!("private relay: {error}"))
}

#[cfg(test)]
mod tests;
