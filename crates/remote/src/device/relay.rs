//! Private TLS relay with an explicit, handshake-authenticated endpoint allowlist.
//! This is independent of device pairing: relay admission never grants engine access.

use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::{
    collections::BTreeSet,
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

mod generation;
mod live;
pub use live::{Health, LiveRelay, Reload};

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

/// Offline setup results. No key material or endpoint identities are included.
#[derive(Debug, Serialize)]
pub struct Preflight {
    pub enabled: bool,
    pub http_bind: SocketAddr,
    pub https_bind: SocketAddr,
    pub approved_endpoints: usize,
    pub warnings: Vec<&'static str>,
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
        Server::spawn(self.server_config(directory).await?)
            .await
            .map_err(relay_error)
    }

    async fn server_config(&self, directory: &Path) -> Result<ServerConfig> {
        if self.http_bind == self.https_bind && self.http_bind.port() != 0 {
            return Err(Error::Invalid(
                "relay HTTP and HTTPS must use different socket addresses".into(),
            ));
        }
        let access = Approved::new(self.approved.clone())?;
        let cert = read_bounded(&directory.join(&self.certificate), false)
            .await
            .map_err(|err| Error::Invalid(format!("relay certificate file: {err}")))?;
        let key = read_bounded(&directory.join(&self.private_key), true)
            .await
            .map_err(|err| Error::Invalid(format!("relay private key file: {err}")))?;
        let certificates = CertificateDer::pem_slice_iter(&cert)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| {
                Error::Invalid("relay certificate file must contain PEM certificates".into())
            })?;
        let private_key = PrivateKeyDer::pem_slice_iter(&key)
            .next()
            .transpose()
            .map_err(|_| {
                Error::Invalid("relay private key file must contain a PEM private key".into())
            })?
            .ok_or_else(|| Error::Invalid("relay TLS private key is missing".into()))?;
        if certificates.is_empty() {
            return Err(Error::Invalid("relay TLS certificate is missing".into()));
        }
        let tls = rustls::ServerConfig::builder_with_provider(iroh_relay::tls::default_provider())
            .with_safe_default_protocol_versions()
            .map_err(relay_error)?
            .with_no_client_auth()
            .with_single_cert(certificates, private_key)
            .map_err(|err| {
                Error::Invalid(format!("relay TLS certificate and private key: {err}"))
            })?;
        let mut relay = RelayConfig::new(self.http_bind);
        relay.tls = Some(TlsConfig::new(
            self.https_bind,
            CertConfig::Manual { server_config: tls },
        ));
        relay.access = Arc::new(access);
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        Ok(config)
    }
}

/// Checks configuration and TLS files without opening sockets or contacting services.
/// This does not check DNS, certificate trust or expiry, or port availability.
pub async fn preflight(path: &Path) -> Result<Preflight> {
    let config = read_config(path).await?;
    config
        .server_config(path.parent().unwrap_or(Path::new(".")))
        .await?;
    let mut warnings = Vec::new();
    if !config.enabled {
        warnings.push("relay is disabled; set enabled to true before serving");
    }
    if config.approved.is_empty() {
        warnings.push("approved is empty; no endpoint can use this relay");
    }
    if config.http_bind.ip().is_unspecified() || config.https_bind.ip().is_unspecified() {
        warnings.push("a listener uses all interfaces; restrict exposure with firewall rules");
    }
    if config.http_bind.port() == 0 || config.https_bind.port() == 0 {
        warnings.push("port 0 selects a port at startup; use fixed ports for deployed relays");
    }
    Ok(Preflight {
        enabled: config.enabled,
        http_bind: config.http_bind,
        https_bind: config.https_bind,
        approved_endpoints: config.approved.len(),
        warnings,
    })
}

async fn read_config(path: &Path) -> Result<Config> {
    let bytes = read_bounded(path, false)
        .await
        .map_err(|err| Error::Invalid(format!("relay configuration file: {err}")))?;
    serde_json::from_slice(&bytes).map_err(|err| {
        // Serde diagnostics can include input values. Report location, not contents.
        Error::Invalid(format!(
            "relay configuration does not match the JSON schema at line {}, column {}; check enabled, http_bind, https_bind, certificate, private_key and approved",
            err.line(),
            err.column()
        ))
    })
}

/// Runs a private relay with explicit SIGHUP reload and SIGUSR1 health reporting.
/// SIGINT and SIGTERM request graceful shutdown. Reports are JSON lines on stdout.
pub async fn run(path: &Path) -> Result<()> {
    // Install management signals before opening listeners.
    #[cfg(unix)]
    let mut reload = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    #[cfg(unix)]
    let mut health = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())?;
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut relay = LiveRelay::start(path).await?;
    report(&relay.health());
    loop {
        tokio::select! {
            result = relay.wait() => return result,
            result = &mut shutdown => {
                let stopped = relay.shutdown().await;
                result?;
                return stopped;
            }
            _ = async {
                #[cfg(unix)]
                { reload.recv().await; }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => {
                match relay.reload().await {
                    Ok(report) => self::report(&report),
                    Err(error) => eprintln!("relay reload rejected: {error}"),
                }
                report(&relay.health());
            }
            _ = async {
                #[cfg(unix)]
                { health.recv().await; }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => report(&relay.health()),
        }
    }
}

fn report(value: &impl Serialize) {
    use std::io::Write;
    // stdout is only a report channel; a closed consumer must not stop the relay.
    let mut out = std::io::stdout().lock();
    let _ = serde_json::to_writer(&mut out, value);
    let _ = writeln!(out);
    let _ = out.flush();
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
