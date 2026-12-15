use super::{Entry, Scheduler};
use crate::session::resources::{
    ScrollbackCompression, SessionMemoryUsage, SessionResourceLimits, SessionThroughput,
};
use crate::{Result, Session, SessionId};
use libghostty_vt::terminal::CompressionActivity;
use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

/// Aggregate native budgets, not a hard process-memory ceiling.
#[derive(Clone, Copy, Debug)]
pub struct ResourcePolicy {
    /// Sum of configured primary scrollback caps. Native pages can exceed these caps.
    /// Active grids, spare pages, renderer state and other allocations remain outside this budget.
    pub scrollback_bytes: Option<usize>,
    /// Total decoded-image allowance across both possible screens of all sessions.
    /// Each session reserves two equal per-screen allowances, even before alternate-screen use.
    pub image_bytes: Option<u64>,
    /// Additional cap while the host marks a session inactive. Lowering it discards old history.
    pub inactive_scrollback_bytes: Option<usize>,
    /// Additional per-screen cap for inactive sessions. Lowering it can evict images.
    pub inactive_image_bytes_per_screen: Option<u64>,
    /// Additional per-owned-PTY output queue cap; transport buffering remains lossless.
    pub output_buffer_bytes: Option<NonZeroUsize>,
    /// Inactive terminals receive bounded native compression steps after this idle delay.
    /// None disables automatic compression. Activity restarts the delay; no polling timer runs.
    pub idle_compression_after: Option<Duration>,
}

impl Default for ResourcePolicy {
    fn default() -> Self {
        Self {
            scrollback_bytes: None,
            image_bytes: None,
            inactive_scrollback_bytes: None,
            inactive_image_bytes_per_screen: None,
            output_buffer_bytes: None,
            idle_compression_after: Some(Duration::from_secs(5)),
        }
    }
}

/// Owner-thread service counters. Durations include parsing, refresh and native idle maintenance.
#[derive(Clone, Copy, Debug, Default)]
pub struct ServiceStatistics {
    pub turns: u64,
    pub bytes_consumed: u64,
    pub service_duration: Duration,
    pub maximum_turn_duration: Duration,
    /// A selected session still had output after reaching the corresponding service budget.
    pub byte_budget_yields: u64,
    pub time_budget_yields: u64,
    pub errors: u64,
}

impl ServiceStatistics {
    pub(super) fn record(
        &mut self,
        bytes: usize,
        duration: Duration,
        byte_yield: bool,
        time_yield: bool,
        error: bool,
    ) {
        self.turns = self.turns.saturating_add(1);
        self.bytes_consumed = self.bytes_consumed.saturating_add(bytes as u64);
        self.service_duration = self.service_duration.saturating_add(duration);
        self.maximum_turn_duration = self.maximum_turn_duration.max(duration);
        self.byte_budget_yields = self
            .byte_budget_yields
            .saturating_add(u64::from(byte_yield));
        self.time_budget_yields = self
            .time_budget_yields
            .saturating_add(u64::from(time_yield));
        self.errors = self.errors.saturating_add(u64::from(error));
    }
}

#[derive(Debug)]
pub struct SessionResourceDiagnostics {
    pub id: SessionId,
    pub active: bool,
    /// Host limits before shared and inactive restrictions.
    pub requested: SessionResourceLimits,
    pub applied: SessionResourceLimits,
    pub memory: SessionMemoryUsage,
    pub throughput: SessionThroughput,
    pub scheduling: ServiceStatistics,
    pub compression_pending: bool,
    pub resource_error: Option<String>,
}

#[derive(Debug)]
pub struct SchedulerDiagnostics {
    pub policy: ResourcePolicy,
    pub service_calls: u64,
    /// Lifetime totals include sessions that were removed.
    pub scheduling: ServiceStatistics,
    pub ready_sessions: usize,
    pub active_sessions: usize,
    pub inactive_sessions: usize,
    /// Measured native pages and decoded images; excludes all other allocations.
    pub native_page_resident_bytes: u64,
    pub native_image_bytes: u64,
    /// Partial native and Rust capacity accounting; not total memory or RSS.
    pub accounted_bytes: u64,
    pub queued_output_bytes: usize,
    pub backpressured_sessions: usize,
    pub sessions: Vec<SessionResourceDiagnostics>,
}

pub(super) struct ManagedResources {
    pub(super) requested: SessionResourceLimits,
    pub(super) applied: SessionResourceLimits,
    pub(super) active: bool,
    pub(super) activity: Option<CompressionActivity>,
    pub(super) due: Option<Instant>,
    pub(super) error: Option<String>,
    pub(super) statistics: ServiceStatistics,
}

impl ManagedResources {
    pub(super) fn new(session: &Session) -> Result<Self> {
        let requested = session.resource_limits()?;
        Ok(Self {
            requested,
            applied: requested,
            active: true,
            activity: None,
            due: None,
            error: None,
            statistics: ServiceStatistics::default(),
        })
    }
}

pub(super) fn entry_deadline(entry: &Entry) -> Option<Instant> {
    match (entry.session.next_deadline(), entry.resources.due) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

pub(super) fn maintain(entry: &mut Entry, policy: ResourcePolicy) -> Result<()> {
    if let Some(error) = entry.resources.error.take() {
        return Err(error);
    }
    let Some(delay) = policy
        .idle_compression_after
        .filter(|_| !entry.resources.active && entry.resources.applied.scrollback_bytes != Some(0))
    else {
        entry.resources.due = None;
        entry.resources.activity = None;
        return Ok(());
    };
    let now = Instant::now();
    let activity = entry.session.resource_activity()?;
    if entry.resources.activity != Some(activity) {
        entry.resources.activity = Some(activity);
        entry.resources.due = now.checked_add(delay);
    }
    if entry.resources.due.is_some_and(|due| due <= now) {
        entry.resources.due = match entry.session.compress_scrollback()? {
            ScrollbackCompression::Pending => Some(now),
            ScrollbackCompression::Complete | ScrollbackCompression::Unsupported => None,
        };
        // Compression itself can update internal activity. Do not mistake that for host use.
        entry.resources.activity = Some(entry.session.resource_activity()?);
    }
    Ok(())
}

impl Scheduler {
    pub fn resource_policy(&self) -> ResourcePolicy {
        self.config.resources
    }

    /// Rebalances current sessions immediately. Native reductions can discard history or images.
    /// A native failure is returned and remains visible in the affected session's next update.
    pub fn set_resource_policy(&mut self, policy: ResourcePolicy) -> Result<()> {
        self.config.resources = policy;
        for entry in self.sessions.values_mut() {
            entry.resources.activity = None;
            entry.resources.due = None;
        }
        let result = self.rebalance_resources();
        self.queue_resource_sessions();
        result
    }

    /// Inactive sessions still parse output and accept input. This never stops a process.
    /// Reactivation restores allowances, not content already evicted under smaller budgets.
    pub fn set_session_active(&mut self, id: SessionId, active: bool) -> Result<bool> {
        let Some(entry) = self.sessions.get_mut(&id) else {
            return Ok(false);
        };
        if entry.resources.active == active {
            return Ok(true);
        }
        entry.resources.active = active;
        entry.resources.activity = None;
        entry.resources.due = None;
        let result = self.rebalance_resources();
        self.queue_resource_sessions();
        result.map(|()| true)
    }

    /// Set the host allowance before shared restrictions. Use this for scheduled sessions.
    pub fn set_session_resource_limits(
        &mut self,
        id: SessionId,
        limits: SessionResourceLimits,
    ) -> Result<bool> {
        let Some(entry) = self.sessions.get_mut(&id) else {
            return Ok(false);
        };
        entry.resources.requested = limits;
        let result = self.rebalance_resources();
        self.queue_resource_sessions();
        result.map(|()| true)
    }

    /// Cheap lifetime service counters, without walking native memory pages.
    pub fn service_statistics(&self) -> ServiceStatistics {
        self.statistics
    }

    /// On-demand memory walk. This never feeds, renders or decompresses terminal state.
    pub fn diagnostics(&self) -> Result<SchedulerDiagnostics> {
        let mut sessions = Vec::with_capacity(self.sessions.len());
        let mut report = SchedulerDiagnostics {
            policy: self.config.resources,
            service_calls: self.service_calls,
            scheduling: self.statistics,
            ready_sessions: self.ready.len(),
            active_sessions: 0,
            inactive_sessions: 0,
            native_page_resident_bytes: 0,
            native_image_bytes: 0,
            accounted_bytes: 0,
            queued_output_bytes: 0,
            backpressured_sessions: 0,
            sessions: Vec::new(),
        };
        for (&id, entry) in &self.sessions {
            let memory = entry.session.memory_usage()?;
            report.native_page_resident_bytes = report
                .native_page_resident_bytes
                .saturating_add(memory.native_page_resident_bytes());
            report.native_image_bytes = report
                .native_image_bytes
                .saturating_add(memory.native_image_bytes());
            report.accounted_bytes = report
                .accounted_bytes
                .saturating_add(memory.accounted_bytes());
            if let Some(output) = memory.output {
                report.queued_output_bytes = report
                    .queued_output_bytes
                    .saturating_add(output.queued_bytes);
                report.backpressured_sessions += usize::from(output.backpressured);
            }
            if entry.resources.active {
                report.active_sessions += 1
            } else {
                report.inactive_sessions += 1
            }
            sessions.push(SessionResourceDiagnostics {
                id,
                active: entry.resources.active,
                requested: entry.resources.requested,
                applied: entry.session.resource_limits()?,
                memory,
                throughput: entry.session.throughput(),
                scheduling: entry.resources.statistics,
                compression_pending: entry.resources.due.is_some(),
                resource_error: entry.resources.error.clone(),
            });
        }
        sessions.sort_unstable_by_key(|session| session.id);
        report.sessions = sessions;
        Ok(report)
    }

    pub(super) fn queue_resource_sessions(&mut self) {
        for (&id, entry) in &mut self.sessions {
            if !entry.queued {
                entry.queued = true;
                self.ready.push_back(id);
            }
        }
    }

    pub(super) fn rebalance_resources(&mut self) -> Result<()> {
        let policy = self.config.resources;
        let mut limits: Vec<_> = self
            .sessions
            .iter()
            .map(|(&id, entry)| {
                let mut limits = entry.resources.requested;
                if !entry.resources.active {
                    limits.scrollback_bytes =
                        min_optional(limits.scrollback_bytes, policy.inactive_scrollback_bytes);
                    limits.image_bytes_per_screen = limits
                        .image_bytes_per_screen
                        .min(policy.inactive_image_bytes_per_screen.unwrap_or(u64::MAX));
                }
                limits.output_buffer_bytes =
                    match (limits.output_buffer_bytes, policy.output_buffer_bytes) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                (id, limits)
            })
            .collect();
        // Stable remainder allocation avoids arbitrary winners as HashMap order changes.
        if policy.scrollback_bytes.is_some() || policy.image_bytes.is_some() {
            limits.sort_unstable_by_key(|(id, _)| *id);
        }
        if let Some(budget) = policy.scrollback_bytes {
            let caps: Vec<_> = limits
                .iter()
                .map(|(_, limits)| limits.scrollback_bytes.unwrap_or(usize::MAX) as u64)
                .collect();
            for ((_, limits), share) in limits.iter_mut().zip(capped_shares(&caps, budget as u64)) {
                limits.scrollback_bytes = Some(share as usize);
            }
        }
        if let Some(budget) = policy.image_bytes {
            let caps: Vec<_> = limits
                .iter()
                .map(|(_, limits)| limits.image_bytes_per_screen)
                .collect();
            for ((_, limits), share) in limits.iter_mut().zip(capped_shares(&caps, budget / 2)) {
                limits.image_bytes_per_screen = share;
            }
        }
        let mut first_error = None;
        for (id, limits) in limits {
            let entry = self.sessions.get_mut(&id).unwrap();
            if entry.resources.applied == limits && entry.resources.error.is_none() {
                continue;
            }
            match entry.session.set_resource_limits(limits) {
                Ok(()) => {
                    entry.resources.applied = limits;
                    entry.resources.error = None;
                }
                Err(error) => {
                    first_error.get_or_insert_with(|| error.clone());
                    entry.resources.error = Some(error);
                }
            }
            if !entry.queued {
                entry.queued = true;
                self.ready.push_back(id);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

fn min_optional(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

// Max-min fair allocation respects smaller host allowances and redistributes unused capacity.
fn capped_shares(caps: &[u64], budget: u64) -> Vec<u64> {
    let mut ordered: Vec<_> = caps.iter().copied().enumerate().collect();
    ordered.sort_unstable_by_key(|&(index, cap)| (cap, index));
    let mut shares = vec![0; caps.len()];
    let mut remaining = budget;
    for (position, &(index, cap)) in ordered.iter().enumerate() {
        let count = (ordered.len() - position) as u64;
        let share = remaining / count;
        if cap <= share {
            shares[index] = cap;
            remaining -= cap;
        } else {
            let remainder = remaining % count;
            for (offset, &(index, _)) in ordered[position..].iter().enumerate() {
                shares[index] = share + u64::from((offset as u64) < remainder);
            }
            break;
        }
    }
    shares
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SchedulerConfig, SessionOptions};

    #[test]
    fn shared_native_caps_redistribute_and_restore_host_allowances() {
        let mut scheduler = Scheduler::new(SchedulerConfig {
            resources: ResourcePolicy {
                scrollback_bytes: Some(1000),
                image_bytes: Some(100),
                ..Default::default()
            },
            ..Default::default()
        });
        let small = scheduler
            .insert(
                Session::replay(SessionOptions {
                    scrollback_max_bytes: Some(100),
                    image_storage_limit: 10,
                    ..Default::default()
                })
                .unwrap(),
            )
            .unwrap();
        let large = scheduler
            .insert(Session::replay(SessionOptions::default()).unwrap())
            .unwrap();
        let a = scheduler.session(small).unwrap().resource_limits().unwrap();
        let b = scheduler.session(large).unwrap().resource_limits().unwrap();
        assert_eq!(
            (a.scrollback_bytes, b.scrollback_bytes),
            (Some(100), Some(900))
        );
        assert_eq!(
            (a.image_bytes_per_screen, b.image_bytes_per_screen),
            (10, 40)
        );
        scheduler.remove(small).unwrap();
        let limits = scheduler.session(large).unwrap().resource_limits().unwrap();
        assert_eq!(limits.scrollback_bytes, Some(1000));
        assert_eq!(limits.image_bytes_per_screen, 50);
        scheduler
            .set_resource_policy(ResourcePolicy::default())
            .unwrap();
        assert_eq!(
            scheduler
                .session(large)
                .unwrap()
                .resource_limits()
                .unwrap()
                .scrollback_bytes,
            None
        );
    }

    #[test]
    fn inactive_caps_prune_history_without_stopping_output_service() {
        let mut scheduler = Scheduler::new(SchedulerConfig {
            resources: ResourcePolicy {
                inactive_scrollback_bytes: Some(0),
                inactive_image_bytes_per_screen: Some(0),
                idle_compression_after: Some(Duration::ZERO),
                ..Default::default()
            },
            ..Default::default()
        });
        let mut session = Session::replay(SessionOptions {
            columns: 8,
            rows: 2,
            ..Default::default()
        })
        .unwrap();
        session.feed(b"\x1b[?25lold\r\nhistory\r\ncurrent").unwrap();
        let id = scheduler.insert(session).unwrap();
        scheduler.set_session_active(id, false).unwrap();
        assert_eq!(scheduler.session(id).unwrap().info().scrollback_rows, 0);
        scheduler.with_session(id, |session| session.feed(b"\r\nnew").unwrap());
        let updates = scheduler.service();
        assert!(updates.iter().all(|update| update.error.is_none()));
        assert!(
            scheduler
                .session(id)
                .unwrap()
                .read("screen", "plain")
                .unwrap()
                .contains("new")
        );
        let report = scheduler.diagnostics().unwrap();
        assert_eq!(report.inactive_sessions, 1);
        assert_eq!(
            report.sessions[0].throughput.ingested_bytes,
            b"\x1b[?25lold\r\nhistory\r\ncurrent\r\nnew".len() as u64
        );
        assert!(!scheduler.wait(Some(Duration::ZERO)));
        scheduler.set_session_active(id, true).unwrap();
        assert_eq!(
            scheduler
                .session(id)
                .unwrap()
                .resource_limits()
                .unwrap()
                .scrollback_bytes,
            None
        );
    }
    #[test]
    fn fair_shares_never_exceed_budget_or_host_caps() {
        assert_eq!(capped_shares(&[0, 2, u64::MAX], 10), [0, 2, 8]);
        assert_eq!(capped_shares(&[u64::MAX, u64::MAX], 1), [1, 0]);
        assert_eq!(
            capped_shares(&[u64::MAX, u64::MAX], u64::MAX),
            [u64::MAX / 2 + 1, u64::MAX / 2]
        );
        assert!(capped_shares(&[], 1).is_empty());
    }
}
