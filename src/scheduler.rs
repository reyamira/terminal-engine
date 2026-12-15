mod resources;
pub use resources::*;
mod wake;

#[cfg(any(feature = "pty", test))]
use crate::SessionOptions;
use crate::{Result, Session, SessionId};
#[cfg(feature = "pty")]
use std::process::Command;
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

/// Limits apply between transport buffers; parsing one buffer is atomic.
#[derive(Clone, Copy, Debug)]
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
}

#[cfg(feature = "pty")]
struct SessionWake {
    id: SessionId,
    token: Arc<()>,
    sender: Sender<Wake>,
    pending: AtomicBool,
    active: AtomicBool,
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
}

/// Owns all sessions on its calling thread. Only notification handles cross threads.
///
/// Call `service` after `wait`, and process host requests before waiting again.
/// Finished sessions stay available for inspection until explicitly removed.
/// No timer runs unless native animation, inactive compression, or a caller timeout requires it.
pub struct Scheduler {
    config: SchedulerConfig,
    sessions: HashMap<SessionId, Entry>,
    ready: VecDeque<SessionId>,
    deadlines: BTreeSet<(Instant, SessionId)>,
    receiver: Receiver<Wake>,
    host: SchedulerWake,
    host_ready: bool,
    statistics: ServiceStatistics,
    service_calls: u64,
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
        };
        Self {
            config,
            sessions: HashMap::new(),
            ready: VecDeque::new(),
            deadlines: BTreeSet::new(),
            receiver,
            host,
            host_ready: false,
            statistics: ServiceStatistics::default(),
            service_calls: 0,
        }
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
        };
        let session = &mut mutation.scheduler.sessions.get_mut(&id).unwrap().session;
        let result = mutate(session);
        Some((session.id(), result))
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
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadlines.first().map(|&(due, _)| due)
    }

    /// Service each selected session once, then put unfinished output at the tail.
    /// Errors belong to their session; they do not stop service of other sessions.
    pub fn service(&mut self) -> Vec<SessionUpdate> {
        self.service_calls = self.service_calls.saturating_add(1);
        self.receive_ready();
        self.queue_deadlines();
        let turns = self.ready.len().min(self.config.sessions_per_service.get());
        let mut updates = Vec::with_capacity(turns);
        for _ in 0..turns {
            let id = self.ready.pop_front().unwrap();
            let entry = self.sessions.get_mut(&id).unwrap();
            entry.queued = false;
            // Rearm before checking the transport. Any later edge owns a new
            // message; readiness already present is caught by the final check.
            #[cfg(feature = "pty")]
            entry.wake.pending.store(false, Ordering::Release);
            let before = entry.reported_revision;
            #[cfg(feature = "pty")]
            let mut byte_budget_yield = false;
            #[cfg(not(feature = "pty"))]
            let byte_budget_yield = false;
            #[cfg(feature = "pty")]
            let mut time_budget_yield = false;
            #[cfg(not(feature = "pty"))]
            let time_budget_yield = false;
            let start = Instant::now();
            #[cfg(feature = "pty")]
            let mut consumed = 0usize;
            #[cfg(not(feature = "pty"))]
            let consumed = 0usize;
            let mut alive = entry.session.is_alive();
            let result = (|| -> Result<()> {
                #[cfg(feature = "pty")]
                {
                    let mut remaining = entry.session.begin_tick();
                    while remaining != 0 {
                        let count = entry.session.consume_output()?;
                        if count == 0 {
                            break;
                        }
                        consumed = consumed.saturating_add(count);
                        remaining = remaining.saturating_sub(count);
                        byte_budget_yield = consumed >= self.config.bytes_per_session.get();
                        let now = Instant::now();
                        time_budget_yield =
                            now.duration_since(start) >= self.config.time_per_session;
                        if byte_budget_yield
                            || time_budget_yield
                            || entry.session.next_deadline().is_some_and(|due| due <= now)
                        {
                            break;
                        }
                    }
                }
                // Publish completion only after refresh can observe that exit.
                // An exit after this snapshot owns a later transport wake.
                alive = entry.session.is_alive();
                entry.session.finish_tick()?;
                resources::maintain(entry, self.config.resources)?;
                Ok(())
            })();
            if let Some(due) = entry.deadline.take() {
                self.deadlines.remove(&(due, id));
            }
            let still_pending = entry.session.pending_output_bytes() != 0;
            if result.is_err() {
                #[cfg(feature = "pty")]
                {
                    entry.suspended = true;
                    entry.wake.pending.store(true, Ordering::Release);
                }
            } else {
                entry.deadline = resources::entry_deadline(entry);
                if let Some(due) = entry.deadline {
                    self.deadlines.insert((due, id));
                }
                if still_pending {
                    entry.queued = true;
                    self.ready.push_back(id);
                }
            }
            let revision = entry.session.revision();
            let elapsed = start.elapsed();
            entry.resources.statistics.record(
                consumed,
                elapsed,
                byte_budget_yield && still_pending,
                time_budget_yield && still_pending,
                result.is_err(),
            );
            self.statistics.record(
                consumed,
                elapsed,
                byte_budget_yield && still_pending,
                time_budget_yield && still_pending,
                result.is_err(),
            );
            entry.reported_revision = Some(revision);
            updates.push(SessionUpdate {
                id,
                revision,
                changed: before != Some(revision),
                bytes_consumed: consumed,
                alive,
                output_drained: entry.session.output_drained(),
                error: result.err(),
            });
        }
        updates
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
                entry.suspended = false;
                entry.wake.pending.store(true, Ordering::Release);
                entry.wake.active.store(true, Ordering::Release);
                entry.session.set_waker(entry.callback.clone());
            }
            if !entry.queued {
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
    }
}

#[cfg(test)]
mod tests;
