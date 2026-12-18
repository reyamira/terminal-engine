//! Independent ownership of a fixed PTY set across application and device restarts.
//!
//! Run this service in a separate process from applications and the device daemon.
//! It retains its [`Host`] until an authenticated stop, its lifetime deadline, or
//! process shutdown. Application disconnects and publication loss never stop PTYs.
//! Orderly shutdown releases owned PTYs. Abrupt death can leave children running.
//! On Linux, use a systemd service with `KillMode=control-group`,
//! `SendSIGKILL=yes`, and a finite `TimeoutStopSec` for crash cleanup, including
//! children that create a new session. Keep the supervisor as the service's main
//! process. Descendants must not have permission to leave its cgroup.
//! On macOS, launchd process-group cleanup does not cover PTYs in new sessions;
//! no equivalent descendant-cleanup guarantee is provided here.
//! Machine restarts do not restore processes; this is live ownership only.
//!
//! [`SupervisorClient::republish`] always requires an explicit session selection
//! and an owner-approved current device loopback address. That address is a trust
//! decision: the stable device-ID reply is a consistency check, not proof that an
//! arbitrary endpoint belongs to a device. The CLI reads a private device control
//! file; it never watches or automatically trusts replacement addresses.
//!
//! Publication retains existing writer-lease rules. Withdrawal waits for lease
//! release before republication. A new application must claim normally; neither
//! the controller nor the supervisor bypasses a current writer or device grants.
//! Keep `controller.key` private. Public IDs and discovery files grant no access.
//! For local-only use, configure `local_apps` and start the CLI with:
//! `terminal-engine-supervisor serve PRIVATE_DIR CONFIG.json`.
//! Use `terminal-engine-supervisor inspect PRIVATE_DIR` to obtain the pinned
//! `local` address. Connect with the separately approved app secret key:
//!
//! ```no_run
//! # async fn connect(address: terminal_engine_remote::EndpointAddr, app_key: terminal_engine_remote::SecretKey) -> terminal_engine_remote::Result<()> {
//! use terminal_engine_remote::{Client, Network, Request, Response};
//! let client = Client::connect(Network::direct(app_key), address).await?;
//! let Response::Sessions(sessions) = client.call(Request::List).await? else { unreachable!() };
//! client.call(Request::Attach { session: sessions[0] }).await?;
//! client.call(Request::Claim).await?;
//! client.call(Request::Release).await?;
//! client.close().await;
//! # Ok(()) }
//! ```

mod ipc;
mod local;
mod storage;

use crate::device::{DeviceClient, Publication, StateLock};
use crate::{EndpointAddr, EndpointId, Error, Host, Result, SessionId, Uuid};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

pub use ipc::SupervisorClient;
pub use storage::{Identity, initialize, read_device_address};

/// Trusted-owner admission settings, independent of grants and PTY lifetime.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub control_connections: usize,
    pub pending_requests: usize,
    pub local_apps: usize,
    pub local_server: crate::ServerConfig,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            control_connections: 16,
            pending_requests: 8,
            local_apps: 64,
            local_server: Default::default(),
        }
    }
}

impl Limits {
    pub fn validate(&self) -> Result<()> {
        self.local_server.validate()?;
        if [self.control_connections, self.pending_requests]
            .into_iter()
            .any(|value| value == 0 || value > tokio::sync::Semaphore::MAX_PERMITS)
            || self.local_apps == 0
        {
            return Err(invalid("supervisor admission exceeds channel capacity"));
        }
        Ok(())
    }
}

/// Explicit lifetime of the owning service, independent of client connections.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "policy", rename_all = "snake_case", deny_unknown_fields)]
pub enum Lifetime {
    /// Run until explicit stop or process shutdown. There is no idle timeout.
    UntilStopped,
    /// Stop all sessions after this many seconds from service startup.
    StopAfter { seconds: u64 },
}

/// Public connection information. Neither this nor any public key is a credential.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Discovery {
    pub address: EndpointAddr,
    /// New for every supervisor process, preventing stale stop/republish requests.
    pub instance: Uuid,
    pub publisher: EndpointId,
    pub device: EndpointId,
    /// Optional terminal-only loopback transport for explicitly approved app keys.
    /// Use `Client::connect(Network::direct(app_key), address)` or a remote Target.
    pub local: Option<EndpointAddr>,
}

/// Authenticated session discovery. Sessions remain available while unpublished.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub instance: Uuid,
    pub publisher: EndpointId,
    pub device: EndpointId,
    pub local: Option<EndpointAddr>,
    pub sessions: Vec<SessionId>,
    /// Empty when disconnected. No automatic retry or republication occurs.
    pub published: Vec<SessionId>,
    pub lifetime: Lifetime,
    #[serde(default)]
    pub limits: Limits,
}

/// Owns a host and its authenticated control service. Dropping it requests stop.
/// Use `shutdown` to wait for publication withdrawal and PTY ownership release.
pub struct Supervisor {
    discovery: Discovery,
    stop: CancellationToken,
    task: Option<JoinHandle<Result<()>>>,
    limits: Limits,
}

/// A validated startup reservation that holds the private directory lock.
/// Create this before launching commands or opening a delivery store.
/// Dropping an unused reservation releases the lock without starting a service.
pub struct PreparedSupervisor {
    directory: PathBuf,
    guard: StateLock,
    identity: Identity,
    service_key: crate::SecretKey,
    publisher_key: crate::SecretKey,
    local_key: crate::SecretKey,
    lifetime: Lifetime,
    deadline: Option<Instant>,
    apps: HashMap<EndpointId, crate::device::Grant>,
    limits: Limits,
}

impl Supervisor {
    /// Lock the private directory and validate credentials, lifetime and local grants.
    /// Use the returned reservation to start a standalone host after command launch.
    pub fn prepare(
        directory: &Path,
        lifetime: Lifetime,
        apps: HashMap<EndpointId, crate::device::Grant>,
    ) -> Result<PreparedSupervisor> {
        Self::prepare_with_limits(directory, lifetime, apps, Limits::default())
    }

    /// Reserve the service with validated owner-selected admission settings.
    pub fn prepare_with_limits(
        directory: &Path,
        lifetime: Lifetime,
        apps: HashMap<EndpointId, crate::device::Grant>,
        limits: Limits,
    ) -> Result<PreparedSupervisor> {
        limits.validate()?;
        let guard = crate::device::lock(directory)?;
        let identity = storage::identity(directory)?;
        let deadline = match lifetime {
            Lifetime::UntilStopped => None,
            Lifetime::StopAfter { seconds: 0 } => return Err(invalid("lifetime must be positive")),
            Lifetime::StopAfter { seconds } => Some(
                Instant::now()
                    .checked_add(Duration::from_secs(seconds))
                    .ok_or_else(|| invalid("lifetime exceeds clock range"))?,
            ),
        };
        local::validate(&apps, &identity, limits.local_apps)?;
        Ok(PreparedSupervisor {
            directory: directory.to_path_buf(),
            guard,
            identity,
            service_key: storage::key(directory, "service.key")?,
            publisher_key: storage::key(directory, "publisher.key")?,
            local_key: storage::key(directory, "local.key")?,
            lifetime,
            deadline,
            apps,
            limits,
        })
    }

    /// Start with credentials created by [`initialize`]. This never publishes.
    /// A delivery-enabled host can be created with `Host::with_delivery`.
    /// Retain a delivery store clone and call `Store::flush` after shutdown to
    /// report queued journal errors. The CLI handles this when delivery is enabled.
    /// Only standalone hosts own PTYs. Embedded hosts are rejected without a
    /// mailbox request. Use [`Self::prepare`] before creating the host if failed
    /// startup must not run commands.
    pub async fn start(directory: &Path, host: Host, lifetime: Lifetime) -> Result<Self> {
        Self::start_with_local_apps(directory, host, lifetime, HashMap::new()).await
    }

    /// Also serve independent local applications without a running device daemon.
    /// Each app needs a distinct private key and an explicit, live terminal-only
    /// grant. `files` grants are rejected. These startup grants may scope sessions
    /// and expire. Existing writer leases apply across both local and device paths.
    /// Use [`Self::prepare`] before command launch to validate these grants and
    /// acquire the service lock before user code can run.
    pub async fn start_with_local_apps(
        directory: &Path,
        host: Host,
        lifetime: Lifetime,
        apps: HashMap<EndpointId, crate::device::Grant>,
    ) -> Result<Self> {
        if !host.owns_processes() {
            return Err(invalid(
                "supervisor requires a standalone host that owns its PTYs",
            ));
        }
        Self::prepare(directory, lifetime, apps)?.start(host).await
    }

    pub fn discovery(&self) -> &Discovery {
        &self.discovery
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Completes after PTYs and publication have been released, including deadline stop.
    pub async fn stopped(&mut self) -> Result<()> {
        let Some(task) = self.task.as_mut() else {
            return Ok(());
        };
        let result = task
            .await
            .map_err(|e| Error::Disconnected(e.to_string()))
            .and_then(|result| result);
        self.task.take();
        result
    }

    /// Withdraw routes, release writer leases, then drop owned PTYs.
    pub async fn shutdown(mut self) -> Result<()> {
        self.stop.cancel();
        self.stopped().await
    }
}

impl PreparedSupervisor {
    /// Transfer standalone PTY ownership into the reserved service.
    /// Embedded hosts are rejected without querying their owner mailbox.
    pub async fn start(self, host: Host) -> Result<Supervisor> {
        if !host.owns_processes() {
            return Err(invalid(
                "supervisor requires a standalone host that owns its PTYs",
            ));
        }
        let Self {
            directory,
            guard,
            identity,
            service_key,
            publisher_key,
            local_key,
            lifetime,
            deadline,
            apps,
            limits,
        } = self;
        let sessions = host.sessions(identity.publisher).await?;
        if sessions.is_empty() || sessions.len() > 256 {
            return Err(invalid("supervisor requires 1 to 256 sessions"));
        }
        let endpoint = ipc::endpoint(service_key).await?;
        let address = endpoint
            .bound_sockets()
            .into_iter()
            .find(|a| a.ip().is_loopback())
            .ok_or_else(|| invalid("supervisor has no loopback socket"))?;
        let host = Arc::new(host);
        let local = local::Local::start(host.clone(), local_key, apps, &identity, limits).await?;
        let discovery = Discovery {
            address: EndpointAddr::from(endpoint.id()).with_ip_addr(address),
            instance: Uuid::new_v4(),
            publisher: identity.publisher,
            device: identity.device,
            local: local.as_ref().map(|local| local.address.clone()),
        };
        if let Err(error) = storage::save_discovery(&directory, &discovery) {
            if let Some(local) = local {
                local.shutdown().await;
            }
            endpoint.close().await;
            return Err(error);
        }
        let stop = CancellationToken::new();
        let (tx, rx) = mpsc::channel(limits.pending_requests);
        let service_stop = stop.clone();
        let actor_stop = stop.clone();
        let state = discovery.clone();
        let task = tokio::spawn(async move {
            let _guard = guard;
            let serving = tokio::spawn(ipc::serve(
                endpoint.clone(),
                identity.controller,
                state.instance,
                tx,
                service_stop,
                limits.control_connections,
            ));
            let result = run(
                host,
                publisher_key,
                state,
                lifetime,
                deadline,
                limits,
                rx,
                &actor_stop,
            );
            // A failed actor must still release local servers, credentials, and the
            // directory lock. Keep cleanup outside its unwind boundary.
            let result = std::panic::AssertUnwindSafe(result)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(Error::Disconnected("supervisor actor panicked".into())));
            if let Some(local) = local {
                local.shutdown().await;
            }
            actor_stop.cancel();
            endpoint.close().await;
            let serving = serving
                .await
                .map_err(|e| Error::Disconnected(e.to_string()));
            let cleanup = storage::remove_discovery(&directory);
            result.and(serving).and(cleanup)
        });
        Ok(Supervisor {
            discovery,
            stop,
            task: Some(task),
            limits,
        })
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Command {
    Status,
    Republish {
        device: EndpointAddr,
        sessions: Vec<SessionId>,
    },
    Withdraw,
    Stop,
}

pub(crate) struct Call {
    pub command: Command,
    pub reply: oneshot::Sender<Result<Status>>,
    pub acknowledged: oneshot::Receiver<()>,
}

struct Active {
    client: DeviceClient,
    control: EndpointId,
    publication: Publication,
    sessions: Vec<SessionId>,
}

impl Active {
    async fn shutdown(self) -> Result<()> {
        let result = self.publication.shutdown().await;
        self.client.close().await;
        result
    }

    async fn disconnect(self) {
        self.publication.disconnect().await;
        self.client.close().await;
    }
}

async fn run(
    host: Arc<Host>,
    publisher: crate::SecretKey,
    discovery: Discovery,
    lifetime: Lifetime,
    deadline: Option<Instant>,
    limits: Limits,
    mut calls: mpsc::Receiver<Call>,
    stop: &CancellationToken,
) -> Result<()> {
    let mut active: Option<Active> = None;
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = async { match deadline { Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await } } => break,
            _ = async { match &active { Some(active) => active.publication.stopped().await,
                None => std::future::pending().await } } => {
                if let Some(previous) = active.take() { previous.shutdown().await?; }
            }
            call = calls.recv() => {
                let Some(call) = call else { break };
                let stopping = matches!(&call.command, Command::Stop);
                let result = execute(call.command, &host, &publisher, &discovery, &mut active, stop, deadline).await;
                let result = match result {
                    Ok(()) => status(&host, &discovery, lifetime, limits, active.as_ref()).await,
                    Err(error) => Err(error),
                };
                let _ = call.reply.send(result);
                if stopping {
                    let _ = tokio::time::timeout(Duration::from_secs(2), call.acknowledged).await;
                    break;
                }
            }
        }
    }
    if let Some(previous) = active.take() {
        previous.shutdown().await?;
    }
    Ok(())
}

async fn status(
    host: &Host,
    discovery: &Discovery,
    lifetime: Lifetime,
    limits: Limits,
    active: Option<&Active>,
) -> Result<Status> {
    Ok(Status {
        instance: discovery.instance,
        publisher: discovery.publisher,
        device: discovery.device,
        local: discovery.local.clone(),
        sessions: host.sessions(discovery.publisher).await?,
        published: active
            .map(|active| active.sessions.clone())
            .unwrap_or_default(),
        lifetime,
        limits,
    })
}

async fn execute(
    command: Command,
    host: &Arc<Host>,
    publisher: &crate::SecretKey,
    discovery: &Discovery,
    active: &mut Option<Active>,
    stop: &CancellationToken,
    deadline: Option<Instant>,
) -> Result<()> {
    match command {
        Command::Status => Ok(()),
        Command::Stop | Command::Withdraw => {
            if let Some(previous) = active.take() {
                previous.shutdown().await?;
            }
            Ok(())
        }
        Command::Republish { device, sessions } => {
            ipc::validate_address(&device)?;
            if sessions.is_empty() || sessions.len() > 256 {
                return Err(invalid("select 1 to 256 sessions"));
            }
            let mut unique = std::collections::HashSet::with_capacity(sessions.len());
            if !sessions.iter().all(|id| unique.insert(*id)) {
                return Err(invalid("duplicate session selection"));
            }
            let available = host.sessions(discovery.publisher).await?;
            if sessions.iter().any(|id| !available.contains(id)) {
                return Err(invalid("unknown supervisor session"));
            }
            let control = device.id;
            let client = DeviceClient::new(device, publisher.clone()).await?;
            let checked = operation(client.device_id(), stop, deadline).await;
            match checked {
                Ok(id) if id == discovery.device => {}
                Ok(_) => {
                    client.close().await;
                    return Err(Error::Denied);
                }
                Err(error) => {
                    client.close().await;
                    return Err(error);
                }
            }
            // Wait for local writer release before publishing anywhere else.
            if let Some(previous) = active.take() {
                if previous.control != control {
                    // An explicitly approved replacement must not wait for an
                    // acknowledgement from a daemon that may have crashed.
                    previous.disconnect().await;
                } else if let Err(error) = previous.shutdown().await {
                    client.close().await;
                    return Err(error);
                }
            }
            match operation(
                client.publish(host.clone(), sessions.clone()),
                stop,
                deadline,
            )
            .await
            {
                Ok(publication) => {
                    *active = Some(Active {
                        client,
                        control,
                        publication,
                        sessions,
                    });
                    Ok(())
                }
                Err(error) => {
                    client.close().await;
                    Err(error)
                }
            }
        }
    }
}

// Lifetime expiry cancels a pending registration, not writer-lease cleanup.
// The caller closes its client before returning after cancellation.
async fn operation<T>(
    future: impl Future<Output = Result<T>>,
    stop: &CancellationToken,
    deadline: Option<Instant>,
) -> Result<T> {
    tokio::select! {
        biased;
        _ = stop.cancelled() => Err(Error::Disconnected("supervisor stopping".into())),
        _ = async { match deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        } } => Err(Error::Disconnected("supervisor lifetime expired".into())),
        result = future => result,
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
