mod budget;
mod diagnostics;

pub use diagnostics::{SchedulerDiagnostics, ServiceStatistics, SessionResourceDiagnostics};

#[cfg(test)]
use budget::distribute_budget;

use super::{Entry, Scheduler};
use crate::session::resources::{ScrollbackCompression, SessionResourceLimits};
use crate::{Result, Session, SessionId};
use libghostty_vt::terminal::CompressionActivity;
use std::{num::NonZeroUsize, time::Duration};
use web_time::Instant;

/// Host memory-pressure events. The host owns the operating-system subscription.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HostMemoryPressure {
    #[default]
    Normal,
    Elevated,
    Critical,
}

impl HostMemoryPressure {
    pub(crate) fn scale(self, bytes: u64) -> u64 {
        bytes
            / match self {
                Self::Normal => 1,
                Self::Elevated => 2,
                Self::Critical => 4,
            }
    }
}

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

impl ResourcePolicy {
    pub(super) fn has_shared_budgets(self) -> bool {
        self.scrollback_bytes.is_some() || self.image_bytes.is_some()
    }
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

pub(super) struct ManagedResources {
    pub(super) requested: SessionResourceLimits,
    pub(super) applied: SessionResourceLimits,
    output_buffer_supported: bool,
    pub(super) active: bool,
    pub(super) activity: Option<CompressionActivity>,
    pub(super) due: Option<Instant>,
    pub(super) error: Option<crate::Error>,
    pub(super) statistics: ServiceStatistics,
}

impl ManagedResources {
    pub(super) fn new(session: &Session) -> Result<Self> {
        let requested = session.resource_limits()?;
        Ok(Self {
            requested,
            applied: requested,
            output_buffer_supported: session.output_buffer_stats().is_some(),
            active: true,
            activity: None,
            due: None,
            error: None,
            statistics: ServiceStatistics::default(),
        })
    }

    pub(super) fn capture_limits(&mut self, limits: SessionResourceLimits) -> bool {
        // A host can change one applied field without replacing its other requested allowances.
        let changed = limits != self.applied;
        if limits.scrollback_bytes != self.applied.scrollback_bytes {
            self.requested.scrollback_bytes = limits.scrollback_bytes;
        }
        if limits.scrollback_lines != self.applied.scrollback_lines {
            self.requested.scrollback_lines = limits.scrollback_lines;
        }
        if limits.image_bytes_per_screen != self.applied.image_bytes_per_screen {
            self.requested.image_bytes_per_screen = limits.image_bytes_per_screen;
        }
        if limits.output_buffer_bytes != self.applied.output_buffer_bytes {
            self.requested.output_buffer_bytes = limits.output_buffer_bytes;
        }
        self.applied = limits;
        changed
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

    pub fn memory_pressure(&self) -> HostMemoryPressure {
        self.memory_pressure
    }

    /// Apply a host event immediately, without a timer or background sampler.
    /// Normal pressure restores allowances, not content already reclaimed.
    pub fn set_memory_pressure(&mut self, pressure: HostMemoryPressure) -> Result<()> {
        self.memory_pressure = pressure;
        let result = self.rebalance_resources();
        self.queue_resource_sessions();
        result
    }

    pub(super) fn effective_resource_policy(&self) -> ResourcePolicy {
        let mut policy = self.config.resources;
        policy.scrollback_bytes = policy
            .scrollback_bytes
            .map(|n| self.memory_pressure.scale(n as u64) as usize);
        policy.image_bytes = policy.image_bytes.map(|n| self.memory_pressure.scale(n));
        policy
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
        let result = self.rebalance_session_resources(id);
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
        let result = self.rebalance_session_resources(id);
        result.map(|()| true)
    }

    pub(super) fn queue_resource_sessions(&mut self) {
        for (&id, entry) in &mut self.sessions {
            if !entry.queued {
                entry.queued = true;
                self.ready.push_back(id);
            }
        }
    }
}

#[cfg(test)]
mod tests;
