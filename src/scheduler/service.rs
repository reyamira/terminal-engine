use super::{Entry, Scheduler, SchedulerConfig, SessionUpdate, resources};
use crate::{Session, SessionId};
#[cfg(feature = "pty")]
use std::sync::atomic::Ordering;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

/// Global limits for one owner turn. A transport buffer is indivisible.
/// `None` leaves that limit unrestricted; zero bytes permits finish work only.
#[derive(Clone, Copy, Debug, Default)]
pub struct ServiceBudget {
    pub bytes: Option<usize>,
    pub deadline: Option<Instant>,
}

/// Finite, interruptible turns for sessions that remain owned by the host.
/// Supply sessions in a stable order for fair rotation across calls.
/// Omit failed sessions until repaired. A configured waker is installed on each
/// supplied session and rearmed when healthy output remains after a turn.
#[derive(Default)]
pub struct SessionService {
    next: usize,
    reported: HashMap<SessionId, u64>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    deadline: Option<Instant>,
    waker_changed: bool,
}

impl SessionService {
    /// The callback must schedule owner-thread service without blocking.
    /// It is installed on supplied sessions at their next service turn.
    pub fn set_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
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
    /// Every supplied healthy session finishes even after interruption or expiry.
    /// Bytes arriving after the entry snapshot wait for the next owner turn.
    pub fn service_while<'a>(
        &mut self,
        sessions: impl IntoIterator<Item = &'a mut Session>,
        budget: ServiceBudget,
        interrupted: impl FnMut() -> bool,
    ) -> Vec<SessionUpdate> {
        let mut targets: Vec<_> = sessions
            .into_iter()
            .map(|session| {
                #[cfg(feature = "pty")]
                if self.waker_changed || !self.reported.contains_key(&session.id()) {
                    if let Some(waker) = &self.waker {
                        session.set_waker(waker.clone());
                    }
                }
                let update = update(session, self.reported.get(&session.id()).copied());
                HostTarget {
                    session,
                    turn: Turn::default(),
                    update,
                }
            })
            .collect();
        self.next = drive(&mut targets, self.next, budget, None, interrupted);
        self.waker_changed = false;
        self.reported.clear();
        self.deadline = None;
        let mut pending = false;
        for target in &mut targets {
            finish_update(target.session, &mut target.update);
            self.reported
                .insert(target.update.id, target.update.revision);
            if target.update.error.is_none() {
                pending |= target.session.pending_output_bytes() != 0;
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
}

trait Targets {
    fn len(&self) -> usize;
    fn target(&mut self, index: usize) -> (&mut Session, &mut Turn, &mut SessionUpdate);
}

struct HostTarget<'a> {
    session: &'a mut Session,
    turn: Turn,
    update: SessionUpdate,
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
    limits: Option<&SchedulerConfig>,
    mut interrupted: impl FnMut() -> bool,
) -> usize {
    let count = targets.len();
    if count == 0 {
        return 0;
    }
    let mut next = next % count;
    let mut deadline = budget.deadline;
    for index in 0..count {
        let (session, turn, _) = targets.target(index);
        *turn = Turn::default();
        #[cfg(feature = "pty")]
        {
            turn.remaining = session.begin_tick();
        }
        deadline = earliest(deadline, session.next_deadline());
    }
    #[cfg(feature = "pty")]
    {
        let mut consumed = 0usize;
        let mut empty = 0;
        while empty < count {
            let byte_yield = budget.bytes.is_some_and(|bytes| consumed >= bytes);
            let time_yield = deadline.is_some_and(|due| Instant::now() >= due);
            if byte_yield || time_yield || interrupted() {
                for index in 0..count {
                    let (_, turn, _) = targets.target(index);
                    turn.byte_yield |= byte_yield && turn.remaining != 0;
                    turn.time_yield |= time_yield && turn.remaining != 0;
                }
                break;
            }
            let (session, turn, update) = targets.target(next);
            next = (next + 1) % count;
            if turn.remaining == 0 || update.error.is_some() {
                empty += 1;
                continue;
            }
            empty = 0;
            let start = Instant::now();
            match session.consume_output() {
                Ok(0) => turn.remaining = 0,
                Ok(bytes) => {
                    consumed = consumed.saturating_add(bytes);
                    update.bytes_consumed = update.bytes_consumed.saturating_add(bytes);
                    turn.remaining = turn.remaining.saturating_sub(bytes);
                }
                Err(error) => {
                    turn.remaining = 0;
                    update.error = Some(error);
                }
            }
            turn.elapsed += start.elapsed();
            if let Some(limits) = limits {
                turn.byte_yield = update.bytes_consumed >= limits.bytes_per_session.get();
                turn.time_yield = turn.elapsed >= limits.time_per_session;
                if turn.byte_yield || turn.time_yield {
                    turn.remaining = 0;
                }
            }
            deadline = earliest(deadline, session.next_deadline());
        }
    }
    #[cfg(not(feature = "pty"))]
    let _ = (&mut next, deadline, limits, &mut interrupted);
    for index in 0..count {
        let (session, turn, update) = targets.target(index);
        if update.error.is_none() {
            let start = Instant::now();
            // Snapshot exit before refresh, so a later exit owns its own wake.
            update.alive = session.is_alive();
            update.error = session.finish_tick().err();
            turn.elapsed += start.elapsed();
        }
    }
    next
}

impl Scheduler {
    /// Stop parsing at the host's absolute boundary, then finish healthy sessions.
    pub fn service_until(&mut self, deadline: Option<Instant>) -> Vec<SessionUpdate> {
        self.service_while(
            ServiceBudget {
                deadline,
                ..ServiceBudget::default()
            },
            || false,
        )
    }

    /// Rotate one buffer at a time within finite entry snapshots.
    /// Global limits and interruption stop parsing, not healthy finish work.
    /// This never waits; the configured waker rearms queued backlog afterward.
    pub fn service_while(
        &mut self,
        budget: ServiceBudget,
        interrupted: impl FnMut() -> bool,
    ) -> Vec<SessionUpdate> {
        self.service_calls = self.service_calls.saturating_add(1);
        self.receive_ready();
        self.queue_deadlines();
        let budget = ServiceBudget {
            deadline: earliest(budget.deadline, self.next_deadline()),
            ..budget
        };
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
            },
            0,
            budget,
            Some(&self.config),
            interrupted,
        );
        // Queue the next unserved buffer first, preserving fairness across turns.
        for offset in 0..count {
            let update = &mut updates[(next + offset) % count];
            let id = update.id;
            let entry = self.sessions.get_mut(&id).unwrap();
            if update.error.is_none() {
                let start = Instant::now();
                update.error = resources::maintain(entry, self.config.resources).err();
                entry.turn.elapsed += start.elapsed();
            }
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
                if still_pending {
                    entry.queued = true;
                    self.ready.push_back(id);
                }
            }
            finish_update(&entry.session, update);
            entry.reported_revision = Some(update.revision);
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
