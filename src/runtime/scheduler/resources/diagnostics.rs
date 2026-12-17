use super::{ResourcePolicy, Scheduler};
use crate::session::resources::{SessionMemoryUsage, SessionResourceLimits, SessionThroughput};
use crate::{Result, SessionId};
use std::time::Duration;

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
    /// Selected ready sessions deferred by the global time budget.
    pub deferred_turns: u64,
    /// Longest consecutive selection deferral before a ready session was serviced.
    pub maximum_ready_wait_turns: u64,
}

impl ServiceStatistics {
    pub(in crate::runtime::scheduler) fn record_deferred(&mut self, wait_turns: u64) {
        self.deferred_turns = self.deferred_turns.saturating_add(1);
        self.maximum_ready_wait_turns = self.maximum_ready_wait_turns.max(wait_turns);
    }

    pub(in crate::runtime::scheduler) fn record(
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
    pub resource_error: Option<crate::Error>,
}

#[derive(Debug)]
pub struct SchedulerDiagnostics {
    pub policy: ResourcePolicy,
    pub effective_policy: ResourcePolicy,
    pub memory_pressure: super::HostMemoryPressure,
    pub service_calls: u64,
    /// Lifetime totals include sessions that were removed.
    pub scheduling: ServiceStatistics,
    pub ready_sessions: usize,
    pub active_sessions: usize,
    pub inactive_sessions: usize,
    /// Measured native pages and decoded images, including view replicas; excludes other allocations.
    pub native_page_resident_bytes: u64,
    pub native_image_bytes: u64,
    /// Partial native and Rust capacity accounting; not total memory or RSS.
    pub accounted_bytes: u64,
    pub queued_output_bytes: usize,
    pub backpressured_sessions: usize,
    pub sessions: Vec<SessionResourceDiagnostics>,
}

impl Scheduler {
    /// Privacy-safe aggregate without allocating per-session diagnostic rows.
    /// Memory walks run only on request. No text, IDs, limits or raw errors escape.
    pub fn metrics(&self) -> Result<crate::observability::SchedulerMetrics> {
        use crate::observability::{IoMetrics, ResourceMetrics, SchedulerMetrics};
        let mut report = SchedulerMetrics {
            sessions: self.sessions.len() as u64,
            ready_sessions: self.ready.len() as u64,
            service_calls: self.service_calls,
            memory_pressure: self.memory_pressure.into(),
            scheduling: self.statistics.into(),
            ..SchedulerMetrics::default()
        };
        for entry in self.sessions.values() {
            report.active_sessions += u64::from(entry.resources.active);
            report.inactive_sessions += u64::from(!entry.resources.active);
            report.compression_pending_sessions += u64::from(entry.resources.due.is_some());
            report.resource_error_sessions += u64::from(entry.resources.error.is_some());
            report
                .resources
                .merge(&ResourceMetrics::from(entry.session.memory_usage()?));
            report.io.merge(&IoMetrics::new(
                entry.session.throughput(),
                &entry.session.diagnostics(),
            ));
        }
        Ok(report)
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
            effective_policy: self.effective_resource_policy(),
            memory_pressure: self.memory_pressure,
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
}
