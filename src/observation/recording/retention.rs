use serde::{Deserialize, Serialize};

/// Opt-in recording limits. Recording stops before exceeding either limit.
/// Both lifecycle events count toward `max_events`. Heap bytes include vector
/// capacity, event payloads, snapshots and checkpoint continuation buffers.
/// Native snapshot creation and allocator overhead are not retained heap bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RetentionLimits {
    pub max_events: usize,
    pub max_heap_bytes: usize,
}

impl RetentionLimits {
    /// Set both required ceilings. Capture validates them before retaining data.
    pub const fn new(max_events: usize, max_heap_bytes: usize) -> Self {
        Self {
            max_events,
            max_heap_bytes,
        }
    }
}

/// The limit that stopped capture. The retained recording is a replayable prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RetentionLimit {
    Events,
    HeapBytes,
}

/// Current capture state, including an automatic stop that awaits retrieval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RetentionStatus {
    pub limits: Option<RetentionLimits>,
    pub stopped: Option<RetentionLimit>,
    pub retained_events: usize,
    pub retained_heap_bytes: usize,
}

/// Grow geometrically without using the space reserved for payload or stop.
/// The caller accounts for payload separately and checks its limit first.
pub(super) fn reserve_bounded<T>(values: &mut Vec<T>, required: usize, max_capacity: usize) {
    if required > values.capacity() {
        let capacity = values
            .capacity()
            .saturating_mul(2)
            .max(required)
            .min(max_capacity);
        values.reserve_exact(capacity - values.len());
    }
}
