use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Inclusive histogram upper bounds. The final bucket also includes larger values.
/// Values are nanoseconds: 1µs, 10µs, 100µs, 1ms, 4ms, 16ms, 64ms, 250ms, 1s, 4s.
pub const LATENCY_BUCKET_UPPER_NANOS: [u64; 10] = [
    1_000,
    10_000,
    100_000,
    1_000_000,
    4_000_000,
    16_000_000,
    64_000_000,
    250_000_000,
    1_000_000_000,
    4_000_000_000,
];

/// Fixed-space histogram. Counters and totals saturate instead of wrapping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LatencySummary {
    pub samples: u64,
    pub total_nanos: u64,
    pub maximum_nanos: u64,
    pub buckets: [u64; 10],
}

impl LatencySummary {
    pub fn record(&mut self, duration: Duration) {
        let nanos = nanos(duration);
        self.samples = self.samples.saturating_add(1);
        self.total_nanos = self.total_nanos.saturating_add(nanos);
        self.maximum_nanos = self.maximum_nanos.max(nanos);
        let index = LATENCY_BUCKET_UPPER_NANOS
            .iter()
            .position(|bound| nanos <= *bound)
            .unwrap_or(9);
        self.buckets[index] = self.buckets[index].saturating_add(1);
    }

    /// A histogram upper bound, not an exact quantile. Returns None without samples
    /// or for percentiles outside 1..=100. The overflow bucket uses the observed max.
    pub fn percentile_upper_bound(&self, percentile: u8) -> Option<Duration> {
        if self.samples == 0 || !(1..=100).contains(&percentile) {
            return None;
        }
        let rank = (u128::from(self.samples) * u128::from(percentile)).div_ceil(100);
        let mut cumulative = 0u128;
        for (index, count) in self.buckets.iter().enumerate() {
            cumulative += u128::from(*count);
            if cumulative >= rank {
                let bound = if index == 9 {
                    self.maximum_nanos
                } else {
                    LATENCY_BUCKET_UPPER_NANOS[index]
                };
                return Some(Duration::from_nanos(bound.min(self.maximum_nanos)));
            }
        }
        None
    }

    pub fn merge(&mut self, other: &Self) {
        self.samples = self.samples.saturating_add(other.samples);
        self.total_nanos = self.total_nanos.saturating_add(other.total_nanos);
        self.maximum_nanos = self.maximum_nanos.max(other.maximum_nanos);
        for (target, source) in self.buckets.iter_mut().zip(other.buckets) {
            *target = target.saturating_add(source);
        }
    }
}

pub(crate) fn nanos(duration: Duration) -> u64 {
    duration.as_nanos().min(u128::from(u64::MAX)) as u64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LatencyStage {
    InputDelivery,
    /// Transport read to owner dispatch, before parsing. Not render or wire latency.
    OutputService,
    Render,
    NetworkRoundTrip,
    Recovery,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LatencyMetrics {
    pub input_delivery: LatencySummary,
    pub output_service: LatencySummary,
    pub render: LatencySummary,
    pub network_round_trip: LatencySummary,
    pub recovery: LatencySummary,
}

impl LatencyMetrics {
    pub fn record(&mut self, stage: LatencyStage, duration: Duration) {
        match stage {
            LatencyStage::InputDelivery => &mut self.input_delivery,
            LatencyStage::OutputService => &mut self.output_service,
            LatencyStage::Render => &mut self.render,
            LatencyStage::NetworkRoundTrip => &mut self.network_round_trip,
            LatencyStage::Recovery => &mut self.recovery,
        }
        .record(duration);
    }

    pub fn merge(&mut self, other: &Self) {
        self.input_delivery.merge(&other.input_delivery);
        self.output_service.merge(&other.output_service);
        self.render.merge(&other.render);
        self.network_round_trip.merge(&other.network_round_trip);
        self.recovery.merge(&other.recovery);
    }
}
