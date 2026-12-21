use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use web_time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LifecycleEvent {
    Subscribed,
    Exited,
    OutputDrained,
    Resized,
    Connected,
    Reconnecting,
    Disconnected,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RenderOutcome {
    Presented,
    Skipped,
    Failed,
    Recovered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DeliveryOutcome {
    Delivered,
    Closed,
    Uncertain,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RecoveryOutcome {
    Restored,
    Resynchronized,
    Rejected,
    Gap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "category", content = "event", rename_all = "snake_case")]
#[non_exhaustive]
pub enum TraceKind {
    Lifecycle(LifecycleEvent),
    Render(RenderOutcome),
    Delivery(DeliveryOutcome),
    Recovery(RecoveryOutcome),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TraceEvent {
    pub sequence: u64,
    /// Relative to recorder creation, never an absolute wall-clock timestamp.
    pub elapsed_nanos: u64,
    pub kind: TraceKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TraceSnapshot {
    pub capacity: usize,
    /// Includes events omitted when trace retention is disabled.
    pub dropped_events: u64,
    pub events: Vec<TraceEvent>,
}

pub(super) struct Trace {
    started: Instant,
    capacity: usize,
    next_sequence: u64,
    dropped: u64,
    events: VecDeque<TraceEvent>,
}

impl Trace {
    pub(super) fn new(capacity: usize) -> crate::Result<Self> {
        if capacity > 4096 {
            return Err(crate::Error::invalid("trace capacity exceeds 4096 events"));
        }
        Ok(Self {
            started: Instant::now(),
            capacity,
            next_sequence: 1,
            dropped: 0,
            events: VecDeque::with_capacity(capacity),
        })
    }

    pub(super) fn push(&mut self, kind: TraceKind) {
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        if self.capacity == 0 {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        if self.events.len() == self.capacity {
            self.events.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.events.push_back(TraceEvent {
            sequence,
            elapsed_nanos: super::latency::nanos(self.started.elapsed()),
            kind,
        });
    }

    pub(super) fn snapshot(&self) -> TraceSnapshot {
        TraceSnapshot {
            capacity: self.capacity,
            dropped_events: self.dropped,
            events: self.events.iter().copied().collect(),
        }
    }
}
