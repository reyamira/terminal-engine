mod shutdown;
pub use shutdown::{SchedulerShutdown, SchedulerShutdownStatus};

use super::{Entry, Scheduler, SchedulerConfig, SessionUpdate, resources};
use crate::{Session, SessionId};
#[cfg(feature = "pty")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const DEFAULT_SERVICE_TIME_BUDGET: Duration = Duration::from_millis(4);
// Keep short responses responsive without letting them starve bulk producers.
#[cfg(feature = "pty")]
const SHORT_OUTPUT_BYTES: usize = 4 * 1024;

/// Explicit limits for one owner turn. A transport buffer is indivisible.
/// `None` leaves that explicit limit unrestricted; zero bytes permits finish work only.
#[derive(Clone, Copy, Debug, Default)]
pub struct ServiceBudget {
    pub bytes: Option<usize>,
    pub deadline: Option<Instant>,
}

/// Finite, interruptible turns for sessions that remain owned by the host.
/// Supply sessions in a stable order for fair rotation across calls.
/// Omit failed sessions until repaired. A configured waker is installed on each
/// supplied session and rearmed when healthy work remains after a turn.
/// Omitting a session from the next turn revokes its callback. Dropping this
/// service revokes all callbacks without changing the sessions' retained state.
///
/// Install a waker before servicing live PTYs. Route its notification to the host
/// event loop; service again on that thread and arm [`Self::next_deadline`].
/// Supply idle sessions too, but exclude failed sessions until the host repairs them.
///
/// ```
/// use std::sync::{Arc, mpsc};
/// use terminal_engine::{Session, SessionOptions, SessionService};
///
/// let (sender, notifications) = mpsc::channel();
/// let mut service = SessionService::default();
/// service.set_waker(Arc::new(move || { let _ = sender.send(()); }));
/// let mut sessions = vec![Session::replay(SessionOptions::default())?];
/// sessions[0].feed(b"host-owned session")?;
/// let updates = service.service(sessions.iter_mut());
/// assert_eq!(updates[0].id, sessions[0].id());
/// let next_timer = service.next_deadline();
/// // Register `notifications` and `next_timer` with the host event loop.
/// # drop((notifications, next_timer));
/// # Ok::<(), terminal_engine::Error>(())
/// ```
#[derive(Default)]
pub struct SessionService {
    next: usize,
    reported: HashMap<SessionId, HostReport>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    deadline: Option<Instant>,
    waker_changed: bool,
    service_time_budget: Option<Duration>,
}

impl SessionService {
    /// Bound service between turns. Even a zero slice allows one buffer
    /// on the first turn unless the caller stops parsing explicitly.
    pub fn set_service_time_budget(&mut self, duration: Duration) {
        self.service_time_budget = Some(duration);
    }

    pub fn service_time_budget(&self) -> Duration {
        self.service_time_budget
            .unwrap_or(DEFAULT_SERVICE_TIME_BUDGET)
    }
    /// The callback must schedule owner-thread service without blocking.
    /// It is installed on supplied sessions at their next service turn.
    /// Replacing it immediately revokes the previous callback on every session.
    pub fn set_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        #[cfg(feature = "pty")]
        for report in self.reported.values_mut() {
            report.ready = None;
        }
        self.waker = Some(waker);
        self.waker_changed = true;
    }

    /// Earliest healthy session animation deadline after the last service turn.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn service<'a>(
        &mut self,
        sessions: impl IntoIterator<Item = &'a mut Session>,
    ) -> Vec<SessionUpdate> {
        self.service_while(sessions, ServiceBudget::default(), || false)
    }

    pub fn service_until<'a>(
        &mut self,
        sessions: impl IntoIterator<Item = &'a mut Session>,
        deadline: Option<Instant>,
    ) -> Vec<SessionUpdate> {
        self.service_while(
            sessions,
            ServiceBudget {
                deadline,
                ..ServiceBudget::default()
            },
            || false,
        )
    }

    /// Check interruption before each buffer, never during native parsing.
    /// Started healthy turns finish after interruption or expiry; later turns defer.
    /// Bytes arriving after the entry snapshot wait for the next owner turn.
    pub fn service_while<'a>(
        &mut self,
        sessions: impl IntoIterator<Item = &'a mut Session>,
        budget: ServiceBudget,
        interrupted: impl FnMut() -> bool,
    ) -> Vec<SessionUpdate> {
        let service_deadline = Instant::now().checked_add(self.service_time_budget());
        let mut targets: Vec<_> = sessions
            .into_iter()
            .map(|session| {
                let mut report = self.reported.remove(&session.id()).unwrap_or_default();
                #[cfg(feature = "pty")]
                if self.waker_changed || report.revision.is_none() {
                    if let Some(waker) = &self.waker {
                        let ready = Arc::new(HostWake {
                            ready: AtomicBool::new(false),
                            notify: waker.clone(),
                        });
                        let weak = Arc::downgrade(&ready);
                        report.ready = Some(ready);
                        session.set_waker(Arc::new(move || {
                            if let Some(ready) = weak.upgrade() {
                                ready.ready.store(true, Ordering::Release);
                                (ready.notify)();
                            }
                        }));
                    }
                }
                let update = update(session, report.revision);
                report.deferred |= update.changed;
                #[cfg(feature = "pty")]
                if let Some(ready) = &report.ready {
                    report.deferred |= ready.ready.swap(false, Ordering::AcqRel);
                }
                HostTarget {
                    session,
                    turn: Turn::default(),
                    update,
                    report,
                }
            })
            .collect();
        // Dropping omitted reports revokes callbacks on sessions no longer supplied.
        self.reported.clear();
        self.next = drive(
            &mut targets,
            self.next,
            budget,
            service_deadline,
            None,
            interrupted,
        );
        self.waker_changed = false;
        self.deadline = None;
        let mut pending = false;
        for target in &mut targets {
            finish_update(target.session, &mut target.update);
            // Hosts supply idle sessions too. Rearming every skipped session
            // would wake forever when one slice cannot cover the list.
            target.report.revision = Some(target.update.revision);
            target.report.deferred &= !target.turn.serviced;
            let deferred = target.report.deferred;
            self.reported
                .insert(target.update.id, std::mem::take(&mut target.report));
            if target.update.error.is_none() {
                pending |= deferred || target.session.pending_output_bytes() != 0;
                self.deadline = earliest(self.deadline, target.session.next_deadline());
            }
        }
        if pending {
            if let Some(waker) = &self.waker {
                waker();
            }
        }
        targets.into_iter().map(|target| target.update).collect()
    }
}

#[derive(Default)]
pub(super) struct Turn {
    #[cfg(feature = "pty")]
    remaining: usize,
    elapsed: Duration,
    byte_yield: bool,
    time_yield: bool,
    serviced: bool,
    wait_turns: u64,
}

trait Targets {
    fn len(&self) -> usize;
    fn target(&mut self, index: usize) -> (&mut Session, &mut Turn, &mut SessionUpdate);
    fn maintain(&mut self, _index: usize) -> crate::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct HostReport {
    revision: Option<u64>,
    deferred: bool,
    #[cfg(feature = "pty")]
    ready: Option<Arc<HostWake>>,
}

#[cfg(feature = "pty")]
struct HostWake {
    ready: AtomicBool,
    notify: Arc<dyn Fn() + Send + Sync>,
}

struct HostTarget<'a> {
    session: &'a mut Session,
    turn: Turn,
    update: SessionUpdate,
    report: HostReport,
}

impl Targets for Vec<HostTarget<'_>> {
    fn len(&self) -> usize {
        Vec::len(self)
    }

    fn target(&mut self, index: usize) -> (&mut Session, &mut Turn, &mut SessionUpdate) {
        let target = &mut self[index];
        (target.session, &mut target.turn, &mut target.update)
    }
}

struct ScheduledTargets<'a> {
    sessions: &'a mut HashMap<SessionId, Entry>,
    updates: &'a mut [SessionUpdate],
    policy: resources::ResourcePolicy,
}

impl Targets for ScheduledTargets<'_> {
    fn len(&self) -> usize {
        self.updates.len()
    }

    fn target(&mut self, index: usize) -> (&mut Session, &mut Turn, &mut SessionUpdate) {
        let update = &mut self.updates[index];
        let entry = self.sessions.get_mut(&update.id).unwrap();
        (&mut entry.session, &mut entry.turn, update)
    }

    fn maintain(&mut self, index: usize) -> crate::Result<()> {
        let entry = self.sessions.get_mut(&self.updates[index].id).unwrap();
        resources::maintain(entry, self.policy)
    }
}

fn update(session: &Session, reported: Option<u64>) -> SessionUpdate {
    let revision = session.revision();
    SessionUpdate {
        id: session.id(),
        revision,
        changed: reported != Some(revision),
        bytes_consumed: 0,
        alive: session.is_alive(),
        output_drained: session.output_drained(),
        error: None,
    }
}

fn finish_update(session: &Session, update: &mut SessionUpdate) {
    let revision = session.revision();
    update.changed |= revision != update.revision;
    update.revision = revision;
    update.output_drained = session.output_drained();
}

fn earliest(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn drive(
    targets: &mut impl Targets,
    next: usize,
    budget: ServiceBudget,
    service_deadline: Option<Instant>,
    limits: Option<&SchedulerConfig>,
    mut interrupted: impl FnMut() -> bool,
) -> usize {
    let count = targets.len();
    if count == 0 {
        return 0;
    }
    let first = next % count;
    let mut next = (first + 1) % count;
    let deadline = earliest(service_deadline, budget.deadline);
    #[cfg(feature = "pty")]
    let mut parsing_interrupted = false;
    #[cfg(feature = "pty")]
    let mut short_output = false;
    #[cfg(feature = "pty")]
    let mut bulk_serviced = false;
    #[cfg(feature = "pty")]
    let mut first_deferred = None;
    for index in 0..count {
        let (session, turn, _) = targets.target(index);
        let wait_turns = turn.wait_turns;
        *turn = Turn {
            wait_turns,
            ..Turn::default()
        };
        #[cfg(feature = "pty")]
        {
            turn.remaining = session.begin_tick();
            short_output |= turn.remaining != 0 && turn.remaining <= SHORT_OUTPUT_BYTES;
        }
        #[cfg(not(feature = "pty"))]
        let _ = session;
    }
    #[cfg(feature = "pty")]
    let mut consumed = 0usize;
    for offset in 0..count {
        let index = (first + offset) % count;
        // The internal slice grants one turn, but cannot override caller limits.
        if offset != 0 && deadline.is_some_and(|due| Instant::now() >= due) {
            next = index;
            break;
        }
        let (session, turn, update) = targets.target(index);
        #[cfg(feature = "pty")]
        if short_output && turn.remaining > SHORT_OUTPUT_BYTES {
            if bulk_serviced {
                first_deferred.get_or_insert(index);
                continue;
            }
            bulk_serviced = true;
        }
        turn.serviced = true;
        turn.wait_turns = 0;
        #[cfg(feature = "pty")]
        while turn.remaining != 0 && update.error.is_none() {
            let byte_yield = budget.bytes.is_some_and(|bytes| consumed >= bytes)
                || limits
                    .is_some_and(|limits| update.bytes_consumed >= limits.bytes_per_session.get());
            let time_yield = if update.bytes_consumed == 0 {
                budget.deadline.is_some_and(|due| Instant::now() >= due)
            } else {
                deadline.is_some_and(|due| Instant::now() >= due)
                    || limits.is_some_and(|limits| turn.elapsed >= limits.time_per_session)
            };
            turn.byte_yield |= byte_yield;
            turn.time_yield |= time_yield;
            if !byte_yield && !time_yield && !parsing_interrupted {
                parsing_interrupted = interrupted();
            }
            if byte_yield || time_yield || parsing_interrupted {
                break;
            }
            // A due native deadline must not become a permanently expired global budget.
            // Parse at least one buffer before finishing animation and exit work.
            if update.bytes_consumed != 0
                && session
                    .next_deadline()
                    .is_some_and(|due| Instant::now() >= due)
            {
                break;
            }
            let start = Instant::now();
            match session.consume_output() {
                Ok(0) => turn.remaining = 0,
                Ok(bytes) => {
                    consumed = consumed.saturating_add(bytes);
                    update.bytes_consumed = update.bytes_consumed.saturating_add(bytes);
                    turn.remaining = turn.remaining.saturating_sub(bytes);
                    next = (index + 1) % count;
                }
                Err(error) => {
                    turn.remaining = 0;
                    update.error = Some(error);
                    next = (index + 1) % count;
                }
            }
            turn.elapsed += start.elapsed();
            // One bulk buffer is enough for a mixed turn. Homogeneous output
            // keeps its configured quantum without delaying short responses.
            if short_output {
                break;
            }
        }
        #[cfg(feature = "pty")]
        {
            turn.byte_yield |= budget.bytes.is_some_and(|bytes| consumed >= bytes)
                || limits
                    .is_some_and(|limits| update.bytes_consumed >= limits.bytes_per_session.get());
            turn.time_yield |= deadline.is_some_and(|due| Instant::now() >= due)
                || limits.is_some_and(|limits| turn.elapsed >= limits.time_per_session);
        }
        #[cfg(not(feature = "pty"))]
        let _ = (limits, &mut interrupted);
        if update.error.is_none() {
            let start = Instant::now();
            // Snapshot exit before refresh, so a later exit owns its own wake.
            update.alive = session.is_alive();
            update.error = session.finish_tick().err();
            turn.elapsed += start.elapsed();
        }
        let healthy = update.error.is_none();
        if healthy {
            let start = Instant::now();
            let result = targets.maintain(index);
            let (_, turn, update) = targets.target(index);
            update.error = result.err();
            turn.elapsed += start.elapsed();
        }
    }
    for index in 0..count {
        let (_, turn, _) = targets.target(index);
        if !turn.serviced {
            turn.time_yield = true;
            turn.wait_turns = turn.wait_turns.saturating_add(1);
        }
    }
    #[cfg(feature = "pty")]
    let next = first_deferred.unwrap_or(next);
    next
}

impl Scheduler {
    /// Stop parsing at the host boundary; finish an already-started healthy turn.
    pub fn service_until(&mut self, deadline: Option<Instant>) -> Vec<SessionUpdate> {
        self.service_while(
            ServiceBudget {
                deadline,
                ..ServiceBudget::default()
            },
            || false,
        )
    }

    /// Rotate finite session turns under global byte and time budgets.
    /// Interruption stops parsing; a started healthy turn still finishes.
    /// This never waits; the configured waker rearms queued backlog afterward.
    pub fn service_while(
        &mut self,
        budget: ServiceBudget,
        interrupted: impl FnMut() -> bool,
    ) -> Vec<SessionUpdate> {
        self.service_calls = self.service_calls.saturating_add(1);
        let service_deadline = Instant::now().checked_add(self.service_time_budget);
        self.receive_ready();
        self.queue_deadlines();
        // Native deadlines select ready work, not expired global parse boundaries.
        let count = self.ready.len().min(self.config.sessions_per_service.get());
        let mut updates = Vec::with_capacity(count);
        for _ in 0..count {
            let id = self.ready.pop_front().unwrap();
            let entry = self.sessions.get_mut(&id).unwrap();
            entry.queued = false;
            // Rearm before the entry snapshot. A later producer edge gets a message.
            #[cfg(feature = "pty")]
            entry.wake.pending.store(false, Ordering::Release);
            updates.push(update(&entry.session, entry.reported_revision));
        }
        let next = drive(
            &mut ScheduledTargets {
                sessions: &mut self.sessions,
                updates: &mut updates,
                policy: self.config.resources,
            },
            0,
            budget,
            service_deadline,
            Some(&self.config),
            interrupted,
        );
        // Queue the next unserved buffer first, preserving fairness across turns.
        for offset in 0..count {
            let update = &mut updates[(next + offset) % count];
            let id = update.id;
            let entry = self.sessions.get_mut(&id).unwrap();
            if let Some(due) = entry.deadline.take() {
                self.deadlines.remove(&(due, id));
            }
            let still_pending = entry.session.pending_output_bytes() != 0;
            if update.error.is_some() {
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
                if still_pending || !entry.turn.serviced {
                    entry.queued = true;
                    self.ready.push_back(id);
                }
            }
            finish_update(&entry.session, update);
            entry.reported_revision = Some(update.revision);
            if entry.turn.serviced {
                entry.resources.statistics.record(
                    update.bytes_consumed,
                    entry.turn.elapsed,
                    entry.turn.byte_yield && still_pending,
                    entry.turn.time_yield && still_pending,
                    update.error.is_some(),
                );
                self.statistics.record(
                    update.bytes_consumed,
                    entry.turn.elapsed,
                    entry.turn.byte_yield && still_pending,
                    entry.turn.time_yield && still_pending,
                    update.error.is_some(),
                );
            } else {
                entry
                    .resources
                    .statistics
                    .record_deferred(entry.turn.wait_turns);
                self.statistics.record_deferred(entry.turn.wait_turns);
            }
        }
        // Pair the producer edge with a level check for interrupted snapshots.
        if !self.ready.is_empty() {
            self.host.notify_owner();
        }
        updates
    }
}

#[cfg(test)]
mod tests;
