use super::Session;
use crate::Result;
use std::{num::NonZeroUsize, time::Duration};
use web_time::Instant;

mod diagnostics;
pub use diagnostics::{PtyDiagnostics, SessionDiagnostics, SessionWork, WorkerKind};
mod memory;

pub(super) use memory::frame_capacity_bytes;
pub use memory::{
    ScreenMemoryAccounting, ScrollbackCompression, SessionMemoryUsage, ViewMemoryAccounting,
};

/// Native limits grow on demand. They do not reserve their configured capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionResourceLimits {
    /// None means unlimited. Native pruning works at complete-page granularity.
    /// Zero erases retained history and disables further scrollback.
    pub scrollback_bytes: Option<usize>,
    /// None means unlimited. Nonzero limits are approximate at native page granularity.
    pub scrollback_lines: Option<usize>,
    /// Applied separately to both primary and alternate screens. Zero disables images.
    pub image_bytes_per_screen: u64,
    /// Owned PTY queue ceiling. Existing queued bytes drain without loss after lowering it.
    /// None leaves the adaptive queue unconstrained. Allocated buffers can exceed this value.
    pub output_buffer_bytes: Option<NonZeroUsize>,
}

impl Default for SessionResourceLimits {
    fn default() -> Self {
        Self {
            scrollback_bytes: None,
            scrollback_lines: None,
            image_bytes_per_screen: u64::MAX,
            output_buffer_bytes: None,
        }
    }
}

impl SessionResourceLimits {
    pub(super) fn apply_native(
        &self,
        terminal: &mut libghostty_vt::Terminal<'_, '_>,
    ) -> Result<()> {
        crate::vt::apply_limits(
            terminal,
            self.scrollback_bytes,
            self.scrollback_lines,
            self.image_bytes_per_screen,
        )
    }
}

/// An atomic observation of the owned PTY output queue, not the OS PTY buffer.
#[derive(Clone, Copy, Debug, Default)]
pub struct OutputBufferStats {
    pub queued_bytes: usize,
    /// Current adaptive backpressure threshold, bounded by max_bytes when configured.
    pub target_bytes: usize,
    pub max_bytes: Option<usize>,
    /// Rust buffer capacities, including reusable spares, excluding allocator overhead.
    pub allocated_buffer_bytes: usize,
    pub received_bytes: u64,
    pub backpressured: bool,
    /// Transitions into a full queue, not blocked OS writes or polling iterations.
    pub backpressure_events: u64,
    /// Time the queue has spent full, including the current interval.
    pub backpressure_duration: Duration,
}

/// Lifetime counters since this Session was constructed, including host-fed and replay output.
#[derive(Clone, Copy, Debug)]
pub struct SessionThroughput {
    pub ingested_bytes: u64,
    pub ingest_batches: u64,
    /// Time inside the VT write path, including synchronous callbacks.
    pub ingest_duration: Duration,
    pub observed_duration: Duration,
}

impl SessionThroughput {
    /// Lifetime wall-clock average. This includes idle time, not just parsing time.
    pub fn bytes_per_second(&self) -> Option<f64> {
        let seconds = self.observed_duration.as_secs_f64();
        (seconds > 0.0).then(|| self.ingested_bytes as f64 / seconds)
    }
}

pub(crate) struct ResourceCounters {
    started: Instant,
    bytes: u64,
    batches: u64,
    duration: Duration,
}

impl Default for ResourceCounters {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            bytes: 0,
            batches: 0,
            duration: Duration::ZERO,
        }
    }
}

impl ResourceCounters {
    pub(crate) fn record_ingest(&mut self, bytes: usize, duration: Duration) {
        self.bytes = self.bytes.saturating_add(bytes as u64);
        self.batches = self.batches.saturating_add(1);
        self.duration = self.duration.saturating_add(duration);
    }

    fn snapshot(&self) -> SessionThroughput {
        SessionThroughput {
            ingested_bytes: self.bytes,
            ingest_batches: self.batches,
            ingest_duration: self.duration,
            observed_duration: self.started.elapsed(),
        }
    }
}

impl Session {
    pub fn resource_limits(&self) -> Result<SessionResourceLimits> {
        #[cfg(feature = "pty")]
        let output_buffer_bytes = self.pty.as_ref().and_then(|pty| pty.output_max_bytes());
        #[cfg(not(feature = "pty"))]
        let output_buffer_bytes = None;
        Ok(SessionResourceLimits {
            scrollback_bytes: self.terminal.scrollback_max_bytes()?,
            scrollback_lines: self.terminal.scrollback_max_lines()?,
            image_bytes_per_screen: self.terminal.kitty_image_storage_limit()?,
            output_buffer_bytes,
        })
    }

    /// Lowering native budgets can discard history and images immediately.
    /// A scheduler may further restrict these limits under its shared policy.
    pub fn set_resource_limits(&mut self, limits: SessionResourceLimits) -> Result<()> {
        limits.apply_native(&mut self.terminal)?;
        self.views.set_resource_limits(&limits);
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            pty.set_output_max_bytes(limits.output_buffer_bytes);
        }
        self.force_changed();
        self.refresh()?;
        Ok(())
    }

    pub fn throughput(&self) -> SessionThroughput {
        self.resources.snapshot()
    }

    pub fn output_buffer_stats(&self) -> Option<OutputBufferStats> {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            return Some(pty.output_stats());
        }
        None
    }
}

#[cfg(test)]
mod tests;
