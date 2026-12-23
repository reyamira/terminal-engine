use super::{
    broker::Broker,
    discovery::Discovery,
    registry::Registry,
    rpc,
    runtime::{Routes, Runtime},
};
use crate::{
    Capture, EndpointAddr, EndpointId, Error, Files, Host, Network, RelayUrl, Result, SecretKey,
    Server, read_key,
};
use iroh::Endpoint;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{Mutex, Notify, RwLock, Semaphore, mpsc},
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

/// Independent owner, application, and enrollment admission pools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdmissionLimits {
    pub local_requests: usize,
    pub owner_requests: usize,
    pub pair_requests: usize,
    pub registry: super::registry::Limits,
}

impl Default for AdmissionLimits {
    fn default() -> Self {
        Self {
            local_requests: 64,
            owner_requests: 8,
            pair_requests: 8,
            registry: Default::default(),
        }
    }
}

impl AdmissionLimits {
    pub fn validate(&self) -> Result<()> {
        self.registry.validate()?;
        let maximum = Semaphore::MAX_PERMITS;
        if [self.local_requests, self.owner_requests, self.pair_requests]
            .into_iter()
            .any(|value| value == 0 || value > maximum)
            || self
                .local_requests
                .checked_add(self.owner_requests)
                .is_none()
        {
            return Err(Error::Invalid(
                "device admission exceeds channel capacity".into(),
            ));
        }
        Ok(())
    }
}

/// No public discovery, tailnet access, file sharing, or processes by default.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub commands: Vec<Vec<String>>,
    pub history: bool,
    pub recording: bool,
    pub files: Option<FileRoot>,
    pub relays: Vec<RelayUrl>,
    pub discovery: Discovery,
    pub admission: AdmissionLimits,
    pub server: crate::ServerConfig,
    #[cfg(feature = "tailnet")]
    pub tailnet: Option<super::tailnet::Tailnet>,
    /// Opt in to both publishing and receiving scoped directory records.
    #[cfg(feature = "directory")]
    pub directory: bool,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRoot {
    pub root: PathBuf,
    pub max_bytes: u64,
}

/// Exclusive reservation of a device or supervisor state directory.
#[derive(Debug)]
pub struct StateLock(File);

impl Drop for StateLock {
    fn drop(&mut self) {
        // A concurrent fork can retain our file description until exec. Unlock
        // explicitly so a new owner can start immediately after shutdown.
        let _ = self.0.unlock();
    }
}

/// All offline changes and the daemon must lock the same sibling, even during key rotation.
pub fn lock(dir: &Path) -> Result<StateLock> {
    let mut name = dir
        .file_name()
        .ok_or_else(|| Error::Invalid("expected a named state directory".into()))?
        .to_owned();
    name.push(".lock");
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(dir.with_file_name(name))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 || metadata.nlink() != 1 {
        return Err(Error::Invalid(
            "state lock must be a private regular file without hard links".into(),
        ));
    }
    file.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => Error::Busy,
        std::fs::TryLockError::Error(e) => Error::Io(e),
    })?;
    Ok(StateLock(file))
}

pub struct Device {
    id: EndpointId,
    local: EndpointAddr,
    admission: AdmissionLimits,
    server_config: crate::ServerConfig,
    stop: CancellationToken,
    task: Option<JoinHandle<()>>,
}
impl Device {
    pub async fn start(dir: &Path, config: Config) -> Result<Self> {
        Self::start_inner(dir, config, None, crate::ClientConfig::default()).await
    }

    /// Serve an existing host. Its owner, not the device configuration, controls
    /// process creation and capture. Keep driving an embedded owner until shutdown.
    pub async fn start_with_host(dir: &Path, config: Config, host: Host) -> Result<Self> {
        if !config.commands.is_empty() || config.history || config.recording {
            return Err(Error::Invalid(
                "an existing host owns its commands, history and recordings".into(),
            ));
        }
        Self::start_inner(dir, config, Some(host), crate::ClientConfig::default()).await
    }

    #[cfg(test)]
    pub(crate) async fn start_with_client_config(
        dir: &Path,
        config: Config,
        client_config: crate::ClientConfig,
    ) -> Result<Self> {
        Self::start_inner(dir, config, None, client_config).await
    }

    async fn start_inner(
        dir: &Path,
        config: Config,
        host: Option<Host>,
        client_config: crate::ClientConfig,
    ) -> Result<Self> {
        client_config.validate()?;
        config.admission.validate()?;
        config.server.validate()?;
        let guard = lock(dir)?;
        let registry = Arc::new(Registry::open_with_limits(dir, config.admission.registry)?);
        let secret = read_key(&dir.join("device.key"))?;
        let owner = read_key(&dir.join("owner.key"))?.public();
        if owner == secret.public() {
            return Err(Error::Invalid("use a distinct owner identity".into()));
        }
        #[cfg(feature = "directory")]
        let directory = if config.directory {
            Some(super::directory::Directory::open(dir, secret.public()).await?)
        } else {
            None
        };
        let host = match host {
            Some(host) => host,
            None => Host::from_commands(
                &config.commands,
                Capture {
                    history: config.history,
                    recording: config.recording,
                },
            )?,
        };
        let files = config
            .files
            .map(|share| Files::new(share.root, share.max_bytes))
            .transpose()?;
        let routes = RwLock::new(Routes::load(&registry, &config.discovery));
        let network = Network {
            secret,
            relays: config.relays.clone(),
        };
        let endpoint = network.bind_device(&config.discovery).await?;
        let id = endpoint.id();
        let loopback = rpc::loopback(SecretKey::generate()).await?;
        let socket = loopback
            .bound_sockets()
            .into_iter()
            .find(|s| s.ip().is_loopback())
            .ok_or_else(|| Error::Disconnected("no loopback address".into()))?;
        let local = EndpointAddr::from(loopback.id()).with_ip_addr(socket);
        let (tx, rx) = mpsc::channel(config.admission.pair_requests);
        let grants = registry.terminal_grants();
        let server = Server::on_endpoint_with_config(
            endpoint.clone(),
            host,
            grants,
            files,
            tx,
            config.server,
        )?;
        let stop = CancellationToken::new();
        let runtime = Runtime {
            admission: config.admission,
            server,
            #[cfg(feature = "directory")]
            directory_watches: Arc::new(Semaphore::new(32)),
            #[cfg(feature = "directory")]
            directory,
            owner,
            broker: Broker::with_config(endpoint.clone(), client_config),
            endpoint,
            relay_urls: config.relays,
            discovery: config.discovery,
            #[cfg(feature = "tailnet")]
            tailnet: config.tailnet,
            registry,
            stop: stop.clone(),
            updates: Mutex::new(()),
            routes,
            changed: Notify::new(),
            reports: tokio::sync::watch::channel(()).0,
        };
        let path = dir.join("control.json");
        let mut out = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut out, &local).map_err(|e| Error::Invalid(e.to_string()))?;
        out.flush()?;
        out.persist(&path).map_err(|e| e.error)?;
        let task = tokio::spawn(async move {
            let _guard = guard;
            run(runtime, loopback, rx).await;
            let _ = std::fs::remove_file(path);
        });
        Ok(Self {
            id,
            local,
            admission: config.admission,
            server_config: config.server,
            stop,
            task: Some(task),
        })
    }
    pub fn id(&self) -> EndpointId {
        self.id
    }
    /// Public local endpoint to distribute to approved apps. Contains no keys or grants.
    pub fn local_addr(&self) -> &EndpointAddr {
        &self.local
    }
    pub fn admission_limits(&self) -> AdmissionLimits {
        self.admission
    }

    pub fn server_config(&self) -> &crate::ServerConfig {
        &self.server_config
    }
    pub async fn stopped(&self) {
        self.stop.cancelled().await;
    }
    pub async fn shutdown(mut self) -> Result<()> {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            task.await.map_err(|e| Error::Disconnected(e.to_string()))?;
        }
        Ok(())
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn run(
    service: Runtime,
    local: Endpoint,
    mut pairs: mpsc::Receiver<iroh::endpoint::Connection>,
) {
    let service = Arc::new(service);
    let _cancel_on_exit = service.stop.clone().drop_guard();
    let mut requests = JoinSet::new();
    let mut enrollments = JoinSet::new();
    let admission = Arc::new(Semaphore::new(service.admission.pair_requests));
    // Authenticated application watches can remain pending indefinitely. Keep
    // their permits separate from both handshakes and owner administration.
    let applications = Arc::new(Semaphore::new(service.admission.local_requests));
    let administration = Arc::new(Semaphore::new(service.admission.owner_requests));
    let mut handshakes = JoinSet::<Option<iroh::endpoint::Connection>>::new();
    let expiry = service.clone();
    requests.spawn(async move { expiry.expire_apps().await });
    loop {
        tokio::select! {
            biased;
            _=service.stop.cancelled()=>break,
            Some(done)=requests.join_next(), if !requests.is_empty()=>if done.is_err(){break},
            Some(done)=enrollments.join_next(), if !enrollments.is_empty()=>if done.is_err(){break},
            Some(handshake)=handshakes.join_next(), if !handshakes.is_empty()=>{
                let Ok(Some(conn))=handshake else { continue };
                let capacity = if conn.remote_id() == service.owner {
                    &administration
                } else {
                    &applications
                };
                let Ok(permit) = capacity.clone().try_acquire_owned() else {
                    conn.close(1u32.into(), b"local request capacity exhausted");
                    continue;
                };
                let state=service.clone();
                let data = applications.clone();
                requests.spawn(async move { rpc::local(&state, conn, permit, &data).await });
            }
            incoming=local.accept()=>{
                let Some(incoming)=incoming else{break};
                if handshakes.len()>=service.admission.local_requests + service.admission.owner_requests {incoming.refuse();continue;}
                handshakes.spawn(async move {
                    timeout(Duration::from_secs(5), incoming).await.ok()?.ok()
                });
            }
            conn=pairs.recv()=>{
                let Some(conn)=conn else{break};
                let Ok(permit) = admission.clone().try_acquire_owned() else {
                    conn.close(1u32.into(), b"pairing busy");
                    continue;
                };
                let state=service.clone();
                enrollments.spawn(async move{rpc::incoming(&state,conn,permit).await;});
            }
        }
    }
    service.stop.cancel();
    pairs.close();
    handshakes.shutdown().await;
    local.close().await;
    while requests.join_next().await.is_some() {}
    while enrollments.join_next().await.is_some() {}
    let service = Arc::into_inner(service).expect("all request owners joined");
    service.broker.shutdown().await;
    service.server.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_rejects_zero_and_platform_overflow() {
        for limits in [
            AdmissionLimits {
                local_requests: 0,
                ..Default::default()
            },
            AdmissionLimits {
                owner_requests: 0,
                ..Default::default()
            },
            AdmissionLimits {
                pair_requests: usize::MAX,
                ..Default::default()
            },
        ] {
            assert!(limits.validate().is_err());
        }
        assert!(
            AdmissionLimits {
                local_requests: 1024,
                owner_requests: 32,
                pair_requests: 128,
                ..Default::default()
            }
            .validate()
            .is_ok()
        );
    }
}
