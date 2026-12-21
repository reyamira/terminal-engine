mod resources;
pub use resources::*;
mod presentation;
mod service;
mod wake;
pub use presentation::PresentationSchedule;
pub use service::{SchedulerShutdown, SchedulerShutdownStatus};
pub use service::{ServiceBudget, SessionService};

#[cfg(any(feature = "pty", test))]
use crate::SessionOptions;
use crate::{Result, Session, SessionId};
#[cfg(feature = "pty")]
use std::process::Command;
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::Duration,
};
use web_time::Instant;

/// Limits apply between transport buffers; parsing one buffer is atomic.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct SchedulerConfig {
    pub bytes_per_session: NonZeroUsize,
    pub time_per_session: Duration,
    pub sessions_per_service: NonZeroUsize,
    pub resources: ResourcePolicy,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            bytes_per_session: NonZeroUsize::new(256 * 1024).unwrap(),
            time_per_session: Duration::from_millis(2),
            sessions_per_service: NonZeroUsize::new(64).unwrap(),
            resources: ResourcePolicy::default(),
        }
    }
}

/// One serviced session. An exit does not imply that final output is drained.
/// Failed sessions stop automatic service until accessed through `with_session`.
#[derive(Debug)]
pub struct SessionUpdate {
    pub id: SessionId,
    pub revision: u64,
    /// Includes revisions produced by host mutations since the previous update.
    pub changed: bool,
    pub bytes_consumed: usize,
    pub alive: bool,
    pub output_drained: bool,
    pub error: Option<crate::Error>,
}

enum Wake {
    #[cfg(feature = "pty")]
    Session(SessionId, Arc<()>),
    Host,
}

/// A thread-safe notification for requests stored in the host's own channel.
/// Publish the request before calling `wake`, then drain requests after `wait`.
#[derive(Clone)]
pub struct SchedulerWake {
    sender: Sender<Wake>,
    pending: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    callback: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
}

#[cfg(feature = "pty")]
struct SessionWake {
    id: SessionId,
    token: Arc<()>,
    sender: Sender<Wake>,
    pending: AtomicBool,
    active: AtomicBool,
    host: SchedulerWake,
}

struct Entry {
    session: Session,
    #[cfg(feature = "pty")]
    wake: Arc<SessionWake>,
    #[cfg(feature = "pty")]
    callback: Arc<dyn Fn() + Send + Sync>,
    queued: bool,
    #[cfg(feature = "pty")]
    suspended: bool,
    reported_revision: Option<u64>,
    deadline: Option<Instant>,
    resources: resources::ManagedResources,
    turn: service::Turn,
}

/// Owns all sessions on its calling thread. Only notification handles cross threads.
///
/// Call `service` after `wait`, and process host requests before waiting again.
/// Finished sessions stay available for inspection until explicitly removed.
/// No timer runs unless native animation, inactive compression, or a caller timeout requires it.
/// Use [`PresentationSchedule`] and `wait_for_presentation` for renderer deadlines.
///
/// Use [`SessionService`] instead when the host must retain direct session ownership.
/// Never move sessions into notification callbacks. Send host requests through a
/// channel, then wake the owner after publishing each request.
///
/// ```
/// use std::sync::mpsc;
/// use terminal_engine::{Scheduler, Session, SessionOptions};
///
/// let mut scheduler = Scheduler::default();
/// let id = scheduler.insert(Session::replay(SessionOptions::default())?)?;
/// let wake = scheduler.wake_handle();
/// let (sender, receiver) = mpsc::channel();
/// let producer = std::thread::spawn(move || {
///     sender.send(b"worker output".to_vec()).unwrap();
///     wake.wake(); // Publish first; notifications can coalesce.
/// });
/// producer.join().unwrap();
///
/// scheduler.wait(None); // Wait does not parse output or dispatch host requests.
/// for bytes in receiver.try_iter() {
///     scheduler.with_session(id, |session| session.feed(&bytes)).unwrap().1?;
/// }
/// let updates = scheduler.service();
/// assert!(updates.iter().any(|update| update.id == id));
/// // Forward this same batch to pending automation before waiting again.
/// # Ok::<(), terminal_engine::Error>(())
/// ```
pub struct Scheduler {
    config: SchedulerConfig,
    memory_pressure: resources::HostMemoryPressure,
    sessions: HashMap<SessionId, Entry>,
    ready: VecDeque<SessionId>,
    deadlines: BTreeSet<(Instant, SessionId)>,
    receiver: Receiver<Wake>,
    host: SchedulerWake,
    host_ready: bool,
    statistics: ServiceStatistics,
    service_calls: u64,
    service_time_budget: Duration,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new(SchedulerConfig::default())
    }
}

impl Scheduler {
    pub fn new(config: SchedulerConfig) -> Self {
        let (sender, receiver) = mpsc::channel();
        let host = SchedulerWake {
            sender,
            pending: Arc::new(AtomicBool::new(false)),
            alive: Arc::new(AtomicBool::new(true)),
            callback: Arc::new(Mutex::new(None)),
        };
        Self {
            config,
            memory_pressure: resources::HostMemoryPressure::Normal,
            sessions: HashMap::new(),
            ready: VecDeque::new(),
            deadlines: BTreeSet::new(),
            receiver,
            host,
            host_ready: false,
            statistics: ServiceStatistics::default(),
            service_calls: 0,
            service_time_budget: service::DEFAULT_SERVICE_TIME_BUDGET,
        }
    }
    /// Limit internal work between buffers and turns. Even a zero slice
    /// allows one buffer on the first turn. Explicit caller limits still apply.
    pub fn set_service_time_budget(&mut self, duration: Duration) {
        self.service_time_budget = duration;
    }

    pub fn service_time_budget(&self) -> Duration {
        self.service_time_budget
    }
    pub fn wake_handle(&self) -> SchedulerWake {
        self.host.clone()
    }
    pub fn len(&self) -> usize {
        self.sessions.len()
    }
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
    pub fn ids(&self) -> impl Iterator<Item = SessionId> + '_ {
        self.sessions.keys().copied()
    }
    pub fn session(&self, id: SessionId) -> Option<&Session> {
        self.sessions.get(&id).map(|entry| &entry.session)
    }

    #[cfg(feature = "pty")]
    pub fn spawn(&mut self, options: SessionOptions) -> Result<SessionId> {
        self.insert(Session::spawn(options)?)
    }

    #[cfg(feature = "pty")]
    pub fn spawn_command(
        &mut self,
        options: SessionOptions,
        command: Command,
    ) -> Result<SessionId> {
        self.insert(Session::spawn_command(options, command)?)
    }

    pub fn insert(&mut self, session: Session) -> Result<SessionId> {
        let id = session.id();
        if self.sessions.contains_key(&id) {
            return Err("session is already scheduled".into());
        }
        let resources = resources::ManagedResources::new(&session)?;
        #[cfg(feature = "pty")]
        let wake = self.session_wake(id);
        #[cfg(feature = "pty")]
        let notify = wake.clone();
        let entry = Entry {
            session,
            #[cfg(feature = "pty")]
            wake,
            #[cfg(feature = "pty")]
            callback: Arc::new(move || notify.notify()),
            queued: false,
            #[cfg(feature = "pty")]
            suspended: false,
            deadline: None,
            reported_revision: None,
            resources,
            turn: service::Turn::default(),
        };
        self.restore_entry(entry);
        if let Err(error) = self.rebalance_session_resources(id) {
            self.take_entry(id);
            if self.config.resources.has_shared_budgets() {
                let _ = self.rebalance_resources();
            }
            return Err(error);
        }
        Ok(id)
    }

    /// Mutate on the owner thread and refresh scheduling afterward, even on panic.
    /// Returns the current identity with the callback result. If the callback
    /// replaces the session, its replacement is registered under its own identity.
    /// The scheduler reinstalls its notification callback after every mutation.
    pub fn with_session<R>(
        &mut self,
        id: SessionId,
        mutate: impl FnOnce(&mut Session) -> R,
    ) -> Option<(SessionId, R)> {
        #[cfg(feature = "pty")]
        self.sessions
            .get(&id)?
            .wake
            .active
            .store(false, Ordering::Release);
        #[cfg(not(feature = "pty"))]
        self.sessions.get(&id)?;
        let mutation = Mutation {
            scheduler: self,
            id,
            presentation_revision: None,
        };
        let session = &mut mutation.scheduler.sessions.get_mut(&id).unwrap().session;
        let result = mutate(session);
        Some((session.id(), result))
    }

    /// Send input on the owner thread and refresh scheduling afterward.
    pub fn send(&mut self, id: SessionId, bytes: &[u8]) -> Result<()> {
        self.with_session(id, |session| session.send(bytes))
            .ok_or_else(|| crate::Error::invalid("session is not scheduled"))?
            .1
    }

    /// Detach notifications and return ownership with the currently applied resource limits.
    pub fn remove(&mut self, id: SessionId) -> Option<Session> {
        let session = self.take_entry(id)?.session;
        // Existing sessions retain any native failure for their next update.
        if self.config.resources.has_shared_budgets() {
            let _ = self.rebalance_resources();
        }
        Some(session)
    }

    /// Earliest native animation or inactive compression deadline. Host mutations requeue their session,
    /// so callers must service ready work before relying on this deadline alone.
    /// Use `presentation_deadline` to include a renderer's deadline.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadlines.first().map(|&(due, _)| due)
    }

    /// Service finite output snapshots, rotating deferred sessions.
    /// Mixed turns service short responses and one bulk buffer.
    /// A started turn finishes even after expiry. Errors remain session-local.
    pub fn service(&mut self) -> Vec<SessionUpdate> {
        self.service_while(ServiceBudget::default(), || false)
    }

    fn take_entry(&mut self, id: SessionId) -> Option<Entry> {
        let mut entry = self.sessions.remove(&id)?;
        #[cfg(feature = "pty")]
        entry.wake.active.store(false, Ordering::Release);
        if let Some(due) = entry.deadline.take() {
            self.deadlines.remove(&(due, id));
        }
        if entry.queued {
            self.ready.retain(|&queued| queued != id);
        }
        entry.queued = false;
        Some(entry)
    }

    fn restore_entry(&mut self, mut entry: Entry) {
        let id = entry.session.id();
        #[cfg(feature = "pty")]
        {
            if id != entry.wake.id {
                entry.wake = self.session_wake(id);
                let wake = entry.wake.clone();
                entry.callback = Arc::new(move || wake.notify());
            }
            entry.suspended = false;
            entry.wake.pending.store(true, Ordering::Release);
            entry.wake.active.store(true, Ordering::Release);
            entry.session.set_waker(entry.callback.clone());
        }
        entry.reported_revision = None;
        entry.queued = true;
        self.sessions.insert(id, entry);
        self.ready.push_back(id);
        self.host.notify_owner();
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.host.alive.store(false, Ordering::Release);
        #[cfg(feature = "pty")]
        for entry in self.sessions.values() {
            entry.wake.active.store(false, Ordering::Release);
        }
    }
}

struct Mutation<'a> {
    scheduler: &'a mut Scheduler,
    id: SessionId,
    presentation_revision: Option<u64>,
}

impl Drop for Mutation<'_> {
    fn drop(&mut self) {
        let entry = self.scheduler.sessions.get_mut(&self.id).unwrap();
        let current_id = entry.session.id();
        let replaced = entry.session.id() != self.id;
        let mut resource_limits_changed = replaced;
        if replaced {
            match resources::ManagedResources::new(&entry.session) {
                Ok(resources) => entry.resources = resources,
                Err(error) => entry.resources.error = Some(error),
            }
            let entry = self.scheduler.take_entry(self.id).unwrap();
            self.scheduler.restore_entry(entry);
        } else {
            #[cfg(feature = "pty")]
            {
                if self
                    .presentation_revision
                    .is_none_or(|revision| revision != entry.session.revision())
                {
                    entry.suspended = false;
                    entry.wake.pending.store(true, Ordering::Release);
                    entry.wake.active.store(true, Ordering::Release);
                    entry.session.set_waker(entry.callback.clone());
                }
            }
            let changed = self
                .presentation_revision
                .is_none_or(|revision| revision != entry.session.revision());
            if changed && !entry.queued {
                entry.queued = true;
                self.scheduler.ready.push_back(self.id);
            }
            match entry.session.resource_limits() {
                Ok(limits) => {
                    resource_limits_changed = entry.resources.capture_limits(limits);
                }
                Err(error) => entry.resources.error = Some(error),
            }
        }
        if resource_limits_changed {
            let _ = self.scheduler.rebalance_session_resources(current_id);
        }
        if replaced
            || self.presentation_revision.is_none_or(|revision| {
                self.scheduler.sessions[&current_id].session.revision() != revision
            })
        {
            self.scheduler.host.notify_owner();
        } else {
            // Presentation can advance native animation timing without a VT mutation.
            let entry = self.scheduler.sessions.get_mut(&current_id).unwrap();
            if let Some(due) = entry.deadline.take() {
                self.scheduler.deadlines.remove(&(due, current_id));
            }
            #[cfg(feature = "pty")]
            let healthy = !entry.suspended;
            #[cfg(not(feature = "pty"))]
            let healthy = true;
            if healthy {
                entry.deadline = resources::entry_deadline(entry);
                if let Some(due) = entry.deadline {
                    self.scheduler.deadlines.insert((due, current_id));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
