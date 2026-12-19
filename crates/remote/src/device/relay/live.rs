//! Live management uses the upstream relay lifecycle and rustls certificate resolver.
use super::generation::Generation;
use super::*;
use std::{net::TcpListener, sync::RwLock};

/// Local operator health. It contains no endpoint IDs or certificate/key contents.
#[derive(Debug, Serialize)]
pub struct Health {
    pub running: bool,
    pub generation: u64,
    pub http_bind: SocketAddr,
    pub https_bind: SocketAddr,
    pub approved_endpoints: usize,
}

/// A completed, validated configuration change.
#[derive(Debug, Serialize)]
pub struct Reload {
    pub generation: u64,
    /// Removing admission requires draining upstream handshakes and connections.
    pub reconnect_required: bool,
}

#[derive(Debug)]
struct Policy {
    approved: BTreeSet<EndpointId>,
    certificate: Arc<dyn rustls::server::ResolvesServerCert>,
}

#[derive(Debug)]
struct LivePolicy(RwLock<Policy>);

impl AccessControl for LivePolicy {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        if self
            .0
            .read()
            .unwrap()
            .approved
            .contains(&request.endpoint_id())
        {
            Access::Allow
        } else {
            Access::Deny {
                reason: Some("endpoint is not approved".into()),
            }
        }
    }
}

impl rustls::server::ResolvesServerCert for LivePolicy {
    fn resolve(
        &self,
        hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        self.0.read().unwrap().certificate.resolve(hello)
    }
}

/// Owns one private relay and its local, explicit management operations.
/// Drop requests cancellation; call `shutdown` to drain and join the owned runtime.
/// Listener addresses cannot change during reload. Start a new relay to change them.
pub struct LiveRelay {
    path: PathBuf,
    config: Config,
    policy: Arc<LivePolicy>,
    // Keep the bound sockets across a drain. Reusing clones avoids a port race.
    http: TcpListener,
    https: TcpListener,
    server: Option<Generation>,
    generation: u64,
}

impl LiveRelay {
    /// Validates the complete configuration before opening private listeners.
    pub async fn start(path: &Path) -> Result<Self> {
        // Anchor reload to the same file even if an embedding application changes cwd.
        let path = std::path::absolute(path)?;
        let config = read_config(&path).await?;
        if !config.enabled {
            return Err(Error::Denied);
        }
        let mut prepared = config.server_config(path.parent().unwrap()).await?;
        let policy = Arc::new(LivePolicy(RwLock::new(policy(&config, &prepared))));
        let http = TcpListener::bind(config.http_bind)?;
        let https = TcpListener::bind(config.https_bind)?;
        install(&mut prepared, &policy, &http, &https)?;
        let server = Generation::prepare(prepared).await?.start().await?;
        Ok(Self {
            path,
            config,
            policy,
            http,
            https,
            server: Some(server),
            generation: 1,
        })
    }

    /// Rereads JSON and both TLS files. Invalid changes leave the service intact.
    /// Additions and TLS rotation preserve connections. Removal drains all clients
    /// because upstream admission precedes connection registration: disconnecting
    /// only registered clients could miss an already admitted handshake.
    pub async fn reload(&mut self) -> Result<Reload> {
        if self.server.is_none() {
            return Err(Error::Invalid("relay is not running".into()));
        }
        let config = read_config(&self.path).await?;
        if !config.enabled {
            return Err(Error::Invalid(
                "use shutdown to stop a running relay".into(),
            ));
        }
        if config.http_bind != self.config.http_bind || config.https_bind != self.config.https_bind
        {
            return Err(Error::Invalid(
                "relay listener changes require a restart".into(),
            ));
        }
        let mut prepared = config.server_config(self.path.parent().unwrap()).await?;
        let candidate = policy(&config, &prepared);
        let reconnect_required = !self.config.approved.is_subset(&config.approved);
        if reconnect_required {
            // Prepare sockets, runtime and thread before touching healthy service.
            install(&mut prepared, &self.policy, &self.http, &self.https)?;
            let replacement = Generation::prepare(prepared).await?;
            // Iroh 1.7 Clients::disconnect is asynchronous and registry-only. It
            // cannot fence admitted, unregistered connections. Upgrades also
            // detach from the supervisor. Join the entire old runtime first.
            self.server.take().unwrap().shutdown().await?;
            *self.policy.0.write().unwrap() = candidate;
            self.server = Some(replacement.start().await?);
        } else {
            // One swap makes TLS and admission visible together. Existing TLS sessions
            // retain their old key; new handshakes resolve the new certificate.
            *self.policy.0.write().unwrap() = candidate;
        }
        self.config = config;
        self.generation += 1;
        Ok(Reload {
            generation: self.generation,
            reconnect_required,
        })
    }

    /// Observes upstream task completion without opening another health listener.
    /// Also use HTTPS GET /healthz for the upstream network liveness probe.
    pub fn health(&mut self) -> Health {
        Health {
            running: self.server.as_ref().is_some_and(Generation::running),
            generation: self.generation,
            http_bind: self.http.local_addr().expect("bound HTTP listener"),
            https_bind: self.https.local_addr().expect("bound HTTPS listener"),
            approved_endpoints: self.config.approved.len(),
        }
    }

    /// Waits for an unexpected upstream stop. Cancellation does not stop the relay.
    pub async fn wait(&mut self) -> Result<()> {
        let Some(server) = &mut self.server else {
            return Err(Error::Remote("private relay is not running".into()));
        };
        let result = server.wait().await;
        self.server.take();
        result?;
        Err(Error::Remote("private relay stopped unexpectedly".into()))
    }

    /// Requests upstream graceful shutdown and waits for all relay tasks to stop.
    pub async fn shutdown(mut self) -> Result<()> {
        if let Some(server) = self.server.take() {
            server.shutdown().await?;
        }
        Ok(())
    }
}

fn policy(config: &Config, prepared: &ServerConfig) -> Policy {
    let CertConfig::Manual { server_config } =
        &prepared.relay.as_ref().unwrap().tls.as_ref().unwrap().cert
    else {
        unreachable!("private relay always uses validated manual TLS")
    };
    Policy {
        approved: config.approved.clone(),
        certificate: server_config.cert_resolver.clone(),
    }
}

fn install(
    config: &mut ServerConfig,
    policy: &Arc<LivePolicy>,
    http: &TcpListener,
    https: &TcpListener,
) -> Result<()> {
    let relay = config.relay.as_mut().unwrap();
    let mut replacement = RelayConfig::from_http_listener(http.try_clone()?)?;
    replacement.access = policy.clone();
    let tls = relay.tls.take().unwrap();
    let CertConfig::Manual { mut server_config } = tls.cert else {
        unreachable!("private relay always uses validated manual TLS")
    };
    server_config.cert_resolver = policy.clone();
    replacement.tls = Some(TlsConfig::from_https_listener(
        https.try_clone()?,
        CertConfig::Manual { server_config },
    )?);
    *relay = replacement;
    Ok(())
}
