use super::latency::nanos;
use crate::{
    SessionDiagnostics,
    resources::{HostMemoryPressure, ServiceStatistics, SessionMemoryUsage, SessionThroughput},
};
use serde::{Deserialize, Serialize};

/// Measured components only. Not process RSS, GPU memory, or complete allocation accounting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResourceMetrics {
    pub native_page_resident_bytes: u64,
    pub native_image_bytes: u64,
    pub accounted_bytes: u64,
    pub attached_views: u64,
    pub queued_output_bytes: u64,
    pub allocated_output_bytes: u64,
    pub backpressured_sessions: u64,
    pub backpressure_events: u64,
    pub backpressure_nanos: u64,
}

impl From<SessionMemoryUsage> for ResourceMetrics {
    fn from(memory: SessionMemoryUsage) -> Self {
        let mut metrics = Self {
            native_page_resident_bytes: memory.native_page_resident_bytes(),
            native_image_bytes: memory.native_image_bytes(),
            accounted_bytes: memory.accounted_bytes(),
            attached_views: memory.views.count as u64,
            ..Self::default()
        };
        if let Some(output) = memory.output {
            metrics.queued_output_bytes = output.queued_bytes as u64;
            metrics.allocated_output_bytes = output.allocated_buffer_bytes as u64;
            metrics.backpressured_sessions = u64::from(output.backpressured);
            metrics.backpressure_events = output.backpressure_events;
            metrics.backpressure_nanos = nanos(output.backpressure_duration);
        }
        metrics
    }
}

impl ResourceMetrics {
    pub fn merge(&mut self, other: &Self) {
        self.native_page_resident_bytes = self
            .native_page_resident_bytes
            .saturating_add(other.native_page_resident_bytes);
        self.native_image_bytes = self
            .native_image_bytes
            .saturating_add(other.native_image_bytes);
        self.accounted_bytes = self.accounted_bytes.saturating_add(other.accounted_bytes);
        self.attached_views = self.attached_views.saturating_add(other.attached_views);
        self.queued_output_bytes = self
            .queued_output_bytes
            .saturating_add(other.queued_output_bytes);
        self.allocated_output_bytes = self
            .allocated_output_bytes
            .saturating_add(other.allocated_output_bytes);
        self.backpressured_sessions = self
            .backpressured_sessions
            .saturating_add(other.backpressured_sessions);
        self.backpressure_events = self
            .backpressure_events
            .saturating_add(other.backpressure_events);
        self.backpressure_nanos = self
            .backpressure_nanos
            .saturating_add(other.backpressure_nanos);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IoMetrics {
    pub ingested_bytes: u64,
    pub ingest_batches: u64,
    pub ingest_nanos: u64,
    pub accepted_input_bytes: u64,
    pub delivered_input_bytes: u64,
}

impl IoMetrics {
    pub(crate) fn new(throughput: SessionThroughput, diagnostics: &SessionDiagnostics) -> Self {
        let mut metrics = Self {
            ingested_bytes: throughput.ingested_bytes,
            ingest_batches: throughput.ingest_batches,
            ingest_nanos: nanos(throughput.ingest_duration),
            ..Self::default()
        };
        if let Some(pty) = &diagnostics.pty {
            metrics.accepted_input_bytes = pty.accepted_input_bytes;
            metrics.delivered_input_bytes = pty.delivered_input_bytes;
        }
        metrics
    }

    pub fn merge(&mut self, other: &Self) {
        self.ingested_bytes = self.ingested_bytes.saturating_add(other.ingested_bytes);
        self.ingest_batches = self.ingest_batches.saturating_add(other.ingest_batches);
        self.ingest_nanos = self.ingest_nanos.saturating_add(other.ingest_nanos);
        self.accepted_input_bytes = self
            .accepted_input_bytes
            .saturating_add(other.accepted_input_bytes);
        self.delivered_input_bytes = self
            .delivered_input_bytes
            .saturating_add(other.delivered_input_bytes);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionMetrics {
    pub state: SessionDiagnostics,
    pub resources: ResourceMetrics,
    pub io: IoMetrics,
}

/// Lifetime owner service evidence, including removed sessions in scheduler totals.
/// Deferrals and wait turns measure selected ready work, not OS scheduling fairness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServiceMetrics {
    pub turns: u64,
    pub bytes_consumed: u64,
    pub service_nanos: u64,
    pub maximum_turn_nanos: u64,
    pub byte_budget_yields: u64,
    pub time_budget_yields: u64,
    pub errors: u64,
    pub deferred_turns: u64,
    pub maximum_ready_wait_turns: u64,
}

impl From<ServiceStatistics> for ServiceMetrics {
    fn from(value: ServiceStatistics) -> Self {
        Self {
            turns: value.turns,
            bytes_consumed: value.bytes_consumed,
            service_nanos: nanos(value.service_duration),
            maximum_turn_nanos: nanos(value.maximum_turn_duration),
            byte_budget_yields: value.byte_budget_yields,
            time_budget_yields: value.time_budget_yields,
            errors: value.errors,
            deferred_turns: value.deferred_turns,
            maximum_ready_wait_turns: value.maximum_ready_wait_turns,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressure {
    #[default]
    Normal,
    Elevated,
    Critical,
}

impl From<HostMemoryPressure> for MemoryPressure {
    fn from(value: HostMemoryPressure) -> Self {
        match value {
            HostMemoryPressure::Normal => Self::Normal,
            HostMemoryPressure::Elevated => Self::Elevated,
            HostMemoryPressure::Critical => Self::Critical,
        }
    }
}

/// Allocation-free aggregate: no per-session rows, identities, or raw errors.
/// Resource and IO sums cover current sessions; service counters cover the lifetime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SchedulerMetrics {
    pub sessions: u64,
    pub active_sessions: u64,
    pub inactive_sessions: u64,
    pub ready_sessions: u64,
    pub compression_pending_sessions: u64,
    pub resource_error_sessions: u64,
    pub service_calls: u64,
    pub memory_pressure: MemoryPressure,
    pub resources: ResourceMetrics,
    pub io: IoMetrics,
    pub scheduling: ServiceMetrics,
}
