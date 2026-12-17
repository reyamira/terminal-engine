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
use serde::Deserialize;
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
    stop: CancellationToken,
    task: Option<JoinHandle<()>>,
}
impl Device {
    pub async fn start(dir: &Path, config: Config) -> Result<Self> {
        Self::start_inner(dir, config, None).await
    }

    /// Serve an existing host. Its owner, not the device configuration, controls
    /// process creation and capture. Keep driving an embedded owner until shutdown.
    pub async fn start_with_host(dir: &Path, config: Config, host: Host) -> Result<Self> {
        if !config.commands.is_empty() || config.history || config.recording {
            return Err(Error::Invalid(
                "an existing host owns its commands, history and recordings".into(),
            ));
        }
        Self::start_inner(dir, config, Some(host)).await
    }

    async fn start_inner(dir: &Path, config: Config, host: Option<Host>) -> Result<Self> {
        let guard = lock(dir)?;
        let registry = Arc::new(Registry::open(dir)?);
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
        let (tx, rx) = mpsc::channel(8);
        let grants = registry.terminal_grants();
        let server = Server::on_endpoint(endpoint.clone(), host, grants, files, tx);
        let stop = CancellationToken::new();
        let runtime = Runtime {
            server,
            #[cfg(feature = "directory")]
            directory_watches: Arc::new(Semaphore::new(32)),
            #[cfg(feature = "directory")]
            directory,
            owner,
            broker: Broker::new(endpoint.clone()),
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

const LOCAL_REQUESTS: usize = 64;
const OWNER_REQUESTS: usize = 8;

async fn run(
    service: Runtime,
    local: Endpoint,
    mut pairs: mpsc::Receiver<iroh::endpoint::Connection>,
) {
    let service = Arc::new(service);
    let _cancel_on_exit = service.stop.clone().drop_guard();
    let mut requests = JoinSet::new();
    let mut enrollments = JoinSet::new();
    let admission = Arc::new(Semaphore::new(8));
    // Authenticated application watches can remain pending indefinitely. Keep
    // their permits separate from both handshakes and owner administration.
    let applications = Arc::new(Semaphore::new(LOCAL_REQUESTS));
    let administration = Arc::new(Semaphore::new(OWNER_REQUESTS));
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
                if handshakes.len()>=LOCAL_REQUESTS + OWNER_REQUESTS {incoming.refuse();continue;}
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
