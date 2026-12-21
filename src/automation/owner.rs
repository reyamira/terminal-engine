//! Dedicated scheduler threads for hosts that exchange requests through a mailbox.
//!
//! The handler keeps host-specific replies and callbacks. This module owns thread
//! startup, request notification, scheduler service, deadline waits, and joining.

use crate::{Scheduler, SchedulerWake, SessionUpdate};
use std::{
    fmt, io,
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle, ThreadId},
    time::Duration,
};
use web_time::Instant;

/// Host state constructed and destroyed on the scheduler thread; it need not be `Send`.
pub trait Handler: 'static {
    type Request: Send + 'static;

    fn scheduler(&mut self) -> &mut Scheduler;
    fn request(&mut self, request: Self::Request);

    /// Poll host waits after service and request dispatch, returning their next deadline.
    fn poll(&mut self, updates: &[SessionUpdate]) -> Option<Instant>;

    /// Finish host replies before scheduler and transport teardown.
    fn stopped(&mut self) {}
}

#[derive(Debug)]
#[non_exhaustive]
pub enum StartError<E> {
    Thread(io::Error),
    Initialize(E),
    Stopped(mpsc::RecvError),
}

impl<E: fmt::Display> fmt::Display for StartError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Thread(error) => error.fmt(f),
            Self::Initialize(error) => error.fmt(f),
            Self::Stopped(error) => error.fmt(f),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for StartError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(match self {
            Self::Thread(error) => error,
            Self::Initialize(error) => error,
            Self::Stopped(error) => error,
        })
    }
}

/// Admission and dispatch limits for one scheduler owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct OwnerConfig {
    pub mailbox_capacity: NonZeroUsize,
    pub requests_per_turn: NonZeroUsize,
    /// Checked between requests; an already-started request is indivisible.
    pub request_time: Duration,
}

impl Default for OwnerConfig {
    fn default() -> Self {
        Self {
            mailbox_capacity: NonZeroUsize::new(256).unwrap(),
            requests_per_turn: NonZeroUsize::new(64).unwrap(),
            request_time: Duration::from_millis(2),
        }
    }
}

impl OwnerConfig {
    /// Check that a mailbox for `R` fits an addressable allocation.
    /// This does not guarantee that memory is available for the allocation.
    pub fn validate_mailbox_capacity<R>(&self) -> io::Result<()> {
        // A bounded channel allocates its slots eagerly. Reject impossible
        // layouts before a foreign caller's capacity can panic in the allocator.
        std::alloc::Layout::array::<(usize, R)>(self.mailbox_capacity.get())
            .map(|_| ())
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "owner mailbox capacity exceeds addressable storage",
                )
            })
    }
}

/// Concurrent lifetime counters. A snapshot can race with admission and dispatch.
#[derive(Clone, Copy, Debug)]
pub struct MailboxStatistics {
    pub capacity: usize,
    pub admitted: u64,
    pub dispatched: u64,
    pub rejected_full: u64,
    pub rejected_stopped: u64,
    pub running: bool,
    /// Approximate admitted backlog; zero after shutdown starts.
    pub queued_requests: u64,
}

#[derive(Default)]
struct State {
    stopping: AtomicBool,
    admitted: AtomicU64,
    dispatched: AtomicU64,
    rejected_full: AtomicU64,
    rejected_stopped: AtomicU64,
}

struct WorkerState(Arc<State>);

impl Drop for WorkerState {
    fn drop(&mut self) {
        self.0.stopping.store(true, Ordering::Release);
    }
}

/// Thread-safe mailbox and lifetime owner for one scheduler thread.
/// Drop requests shutdown and joins, except when dropped inside an owner callback.
pub struct Owner<R: Send + 'static> {
    sender: mpsc::SyncSender<R>,
    state: Arc<State>,
    config: OwnerConfig,
    wake: SchedulerWake,
    thread: ThreadId,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl<R: Send + 'static> Owner<R> {
    pub fn spawn<H, E>(
        name: &str,
        initialize: impl FnOnce() -> Result<H, E> + Send + 'static,
    ) -> Result<Self, StartError<E>>
    where
        H: Handler<Request = R>,
        E: Send + 'static,
    {
        Self::spawn_with_config(name, OwnerConfig::default(), initialize)
    }

    pub fn spawn_with_config<H, E>(
        name: &str,
        config: OwnerConfig,
        initialize: impl FnOnce() -> Result<H, E> + Send + 'static,
    ) -> Result<Self, StartError<E>>
    where
        H: Handler<Request = R>,
        E: Send + 'static,
    {
        config
            .validate_mailbox_capacity::<R>()
            .map_err(StartError::Thread)?;
        let (sender, receiver) = mpsc::sync_channel(config.mailbox_capacity.get());
        let state = Arc::new(State::default());
        let worker_state = state.clone();
        let (ready, started) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _lifetime = WorkerState(worker_state.clone());
                match initialize() {
                    Ok(mut handler) => {
                        if ready.send(Ok(handler.scheduler().wake_handle())).is_ok() {
                            run(&mut handler, receiver, &worker_state, config);
                            handler.stopped();
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })
            .map_err(StartError::Thread)?;
        let thread = worker.thread().id();
        match started.recv() {
            Ok(Ok(wake)) => Ok(Self {
                sender,
                state,
                config,
                wake,
                thread,
                worker: Mutex::new(Some(worker)),
            }),
            result => {
                let _ = worker.join();
                Err(match result {
                    Ok(Err(error)) => StartError::Initialize(error),
                    Err(error) => StartError::Stopped(error),
                    Ok(Ok(_)) => unreachable!(),
                })
            }
        }
    }

    pub fn thread_id(&self) -> ThreadId {
        self.thread
    }

    pub fn is_current(&self) -> bool {
        thread::current().id() == self.thread
    }

    pub fn wake_handle(&self) -> SchedulerWake {
        self.wake.clone()
    }

    /// Admit without waiting. Full and stopped mailboxes return the original request.
    /// Publish before waking, so coalesced notifications cannot lose the request.
    pub fn send(&self, request: R) -> Result<(), mpsc::TrySendError<R>> {
        if self.state.stopping.load(Ordering::Acquire) {
            self.state.rejected_stopped.fetch_add(1, Ordering::Relaxed);
            return Err(mpsc::TrySendError::Disconnected(request));
        }
        match self.sender.try_send(request) {
            Ok(()) => {
                self.state.admitted.fetch_add(1, Ordering::Relaxed);
                self.wake.wake();
                Ok(())
            }
            Err(mpsc::TrySendError::Full(request)) => {
                if self.state.stopping.load(Ordering::Acquire) {
                    self.state.rejected_stopped.fetch_add(1, Ordering::Relaxed);
                    Err(mpsc::TrySendError::Disconnected(request))
                } else {
                    self.state.rejected_full.fetch_add(1, Ordering::Relaxed);
                    Err(mpsc::TrySendError::Full(request))
                }
            }
            Err(error) => {
                self.state.rejected_stopped.fetch_add(1, Ordering::Relaxed);
                Err(error)
            }
        }
    }

    /// Admission and dispatch budgets used by this worker.
    pub fn config(&self) -> OwnerConfig {
        self.config
    }

    pub fn statistics(&self) -> MailboxStatistics {
        let admitted = self.state.admitted.load(Ordering::Relaxed);
        let dispatched = self.state.dispatched.load(Ordering::Relaxed);
        let running = !self.state.stopping.load(Ordering::Acquire);
        MailboxStatistics {
            capacity: self.config.mailbox_capacity.get(),
            admitted,
            dispatched,
            rejected_full: self.state.rejected_full.load(Ordering::Relaxed),
            rejected_stopped: self.state.rejected_stopped.load(Ordering::Relaxed),
            running,
            queued_requests: if running {
                admitted.saturating_sub(dispatched)
            } else {
                0
            },
        }
    }

    /// Return after scheduler and child transport teardown. Owner callbacks cannot join.
    pub fn shutdown(&self) -> thread::Result<()> {
        if self.is_current() {
            self.stop();
            return Ok(());
        }
        let mut worker = self.worker.lock().unwrap();
        if let Some(worker) = worker.take() {
            self.stop();
            worker.join()
        } else {
            Ok(())
        }
    }

    fn stop(&self) {
        self.state.stopping.store(true, Ordering::Release);
        self.wake.wake();
    }
}

impl<R: Send + 'static> Drop for Owner<R> {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn run<H: Handler>(
    handler: &mut H,
    receiver: mpsc::Receiver<H::Request>,
    state: &State,
    config: OwnerConfig,
) {
    let mut deadline = None;
    while !state.stopping.load(Ordering::Acquire) {
        let updates = handler.scheduler().service_while(
            crate::ServiceBudget {
                bytes: None,
                deadline,
            },
            || state.stopping.load(Ordering::Acquire),
        );
        let started = Instant::now();
        let mut drained = false;
        for index in 0..config.requests_per_turn.get() {
            if state.stopping.load(Ordering::Acquire) {
                return;
            }
            if deadline.is_some_and(|due| Instant::now() >= due) {
                break;
            }
            if index != 0 && started.elapsed() >= config.request_time {
                break;
            }
            match receiver.try_recv() {
                Ok(request) => {
                    state.dispatched.fetch_add(1, Ordering::Relaxed);
                    handler.request(request);
                }
                Err(mpsc::TryRecvError::Disconnected) => return,
                Err(mpsc::TryRecvError::Empty) => {
                    drained = true;
                    break;
                }
            }
        }
        if state.stopping.load(Ordering::Acquire) {
            return;
        }
        deadline = handler.poll(&updates);
        if drained && !state.stopping.load(Ordering::Acquire) {
            handler.scheduler().wait_until(deadline);
        }
    }
}

#[cfg(test)]
mod tests;
