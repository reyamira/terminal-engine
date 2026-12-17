//! Optional device runtime for a synchronous session-owning event loop.
//!
//! Startup returns immediately. A dedicated thread owns the Tokio runtime and
//! performs startup, filesystem work, and network cleanup. The application keeps
//! its sessions and `EmbeddedHost` on their original thread. Share sessions
//! explicitly, service them, call `pump`, then wait on the application's waker.
//!
//! On cancellation or background failure, the waker schedules an owner turn.
//! That turn shuts down the embedded owner before network shutdown can proceed.
//! Keep pumping until stopped, or call `begin_shutdown`/`shutdown`. Drop signals
//! the same owner-first cleanup without joining a thread or blocking an executor.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use terminal_engine::Scheduler;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::{Config, Device};
use crate::{
    EmbeddedHost, EndpointAddr, EndpointId, Error, Host, HostedSessions, Result, SessionId,
};

#[cfg(test)]
mod tests;
mod worker;

#[derive(Debug, Clone)]
pub enum ManagedStatus {
    Starting,
    Running {
        id: EndpointId,
        local_addr: EndpointAddr,
    },
    /// The owner must acknowledge shutdown through `pump` or `begin_shutdown`.
    Stopping {
        error: Option<String>,
    },
    Stopped {
        error: Option<String>,
    },
}

/// Thread-affine embedded owner with a separately managed device runtime.
/// No sessions, history, recordings, files, or discovery are enabled by this wrapper.
/// The supplied `Config` controls network services; sharing remains explicit.
pub struct ManagedHost {
    owner: EmbeddedHost,
    signals: Arc<Signals>,
}

struct Signals {
    status: watch::Sender<ManagedStatus>,
    stop: CancellationToken,
    owner_done: Mutex<Option<oneshot::Sender<()>>>,
    error: Mutex<Option<String>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl ManagedHost {
    /// Start without waiting for networking or disk work on the calling thread.
    /// The scheduler remains the application's property and is never driven here.
    pub fn with_scheduler(
        dir: impl Into<PathBuf>,
        config: Config,
        scheduler: &Scheduler,
    ) -> Result<Self> {
        let wake = scheduler.wake_handle();
        let (host, owner) = Host::embedded(scheduler);
        Self::start(
            dir.into(),
            config,
            host,
            owner,
            Arc::new(move || {
                wake.wake();
            }),
        )
    }

    /// For direct owners, the callback only schedules work on the owning thread.
    pub fn with_waker(
        dir: impl Into<PathBuf>,
        config: Config,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        let (host, owner) = Host::embedded_with_waker(wake.clone());
        Self::start(dir.into(), config, host, owner, wake)
    }

    fn start(
        dir: PathBuf,
        config: Config,
        host: Host,
        mut owner: EmbeddedHost,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        let (owner_done, owner_stopped) = oneshot::channel();
        let (status, _) = watch::channel(ManagedStatus::Starting);
        let signals = Arc::new(Signals {
            status,
            stop: CancellationToken::new(),
            owner_done: Mutex::new(Some(owner_done)),
            error: Mutex::new(None),
            wake,
        });
        let worker_signals = signals.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("terminal-device-runtime".into())
            .spawn(move || worker::run(dir, config, host, worker_signals, owner_stopped))
        {
            owner.shutdown();
            return Err(Error::Io(error));
        }
        Ok(Self { owner, signals })
    }

    pub fn status(&self) -> ManagedStatus {
        self.signals.status.borrow().clone()
    }

    /// Observe startup and shutdown without polling. No credential is included.
    pub fn subscribe(&self) -> watch::Receiver<ManagedStatus> {
        self.signals.status.subscribe()
    }

    /// Cancellation schedules an owner turn even when no terminal traffic arrives.
    /// Cancelling a clone requests shutdown; it does not acknowledge owner cleanup.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.signals.stop.clone()
    }

    pub fn share(&mut self, sessions: &mut impl HostedSessions, id: SessionId) -> Result<()> {
        if self.stopping() {
            self.begin_shutdown();
            return Err(Error::Disconnected("managed host stopping".into()));
        }
        self.owner.share(sessions, id)
    }

    pub fn unshare(&mut self, id: SessionId) -> bool {
        self.owner.unshare(id)
    }

    pub fn allow_recording_export(&mut self, id: SessionId, allow: bool) -> Result<()> {
        if self.stopping() {
            self.begin_shutdown();
            return Err(Error::Disconnected("managed host stopping".into()));
        }
        self.owner.allow_recording_export(id, allow)
    }

    /// Run after servicing local sessions and before parking the owner event loop.
    /// A stop notification acknowledges owner cleanup without waiting for networking.
    pub fn pump(&mut self, sessions: &mut impl HostedSessions) -> Result<()> {
        if self.stopping() {
            self.begin_shutdown();
            return Ok(());
        }
        if let Err(error) = self.owner.pump(sessions) {
            self.signals.record_error(error.to_string());
            self.begin_shutdown();
            return Err(error);
        }
        Ok(())
    }

    /// Release observers and leases first, then permit background network cleanup.
    /// This does not stop, remove, or service the application's sessions.
    pub fn begin_shutdown(&mut self) {
        self.owner.shutdown();
        if let Some(done) = self.signals.owner_done.lock().unwrap().take() {
            let _ = done.send(());
        }
        self.signals.stop.cancel();
    }

    /// Stop the owner now and asynchronously wait for complete runtime cleanup.
    /// Dropping this future still leaves shutdown requested and the owner released.
    pub async fn shutdown(&mut self) -> Result<()> {
        self.begin_shutdown();
        self.wait_stopped().await
    }

    /// Wait for cleanup after `begin_shutdown` or an owner stop turn.
    /// This method does not pump or acknowledge the owner itself.
    pub async fn wait_stopped(&self) -> Result<()> {
        let mut status = self.subscribe();
        loop {
            if let ManagedStatus::Stopped { error } = &*status.borrow_and_update() {
                return match error {
                    Some(error) => Err(Error::Disconnected(error.clone())),
                    None => Ok(()),
                };
            }
            status
                .changed()
                .await
                .map_err(|_| Error::Disconnected("managed runtime lost".into()))?;
        }
    }

    fn stopping(&self) -> bool {
        self.signals.stop.is_cancelled()
            || matches!(
                self.status(),
                ManagedStatus::Stopping { .. } | ManagedStatus::Stopped { .. }
            )
    }
}

impl Drop for ManagedHost {
    fn drop(&mut self) {
        self.begin_shutdown();
    }
}

impl Signals {
    fn record_error(&self, error: String) {
        self.error.lock().unwrap().get_or_insert(error);
    }

    fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    fn publish(&self, status: ManagedStatus) {
        self.status.send_replace(status);
        (self.wake)();
    }

    async fn stop_owner(&self, done: &mut oneshot::Receiver<()>) {
        self.publish(ManagedStatus::Stopping {
            error: self.error(),
        });
        let _ = done.await;
    }
}
