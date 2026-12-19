//! Content-free, bounded metrics and lifecycle evidence.
//!
//! Snapshots never contain terminal text, identifiers, addresses, paths, labels,
//! or raw errors. They describe engine boundaries, not application execution.
//! Owners decide when to export them; this module starts no tasks or timers.

#[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
mod graphics;
#[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
pub use graphics::{FramePacing, GraphicsBackend, GraphicsReport};
mod latency;
mod metrics;
mod trace;

pub use latency::{LATENCY_BUCKET_UPPER_NANOS, LatencyMetrics, LatencyStage, LatencySummary};
pub use metrics::{
    IoMetrics, MemoryPressure, ResourceMetrics, SchedulerMetrics, ServiceMetrics, SessionMetrics,
};
pub use trace::{
    DeliveryOutcome, LifecycleEvent, RecoveryOutcome, RenderOutcome, TraceEvent, TraceKind,
    TraceSnapshot,
};

use crate::{InputDeliveryState, InputReceipt, Result, Session, stream};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

/// Cumulative event counts, independent of trace retention.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EventMetrics {
    pub output_batches: u64,
    pub output_bytes: u64,
    pub lifecycle_events: u64,
    pub rendered_frames: u64,
    pub skipped_frames: u64,
    pub render_failures: u64,
    pub render_recoveries: u64,
    pub delivered_inputs: u64,
    pub closed_inputs: u64,
    pub uncertain_inputs: u64,
    pub rejected_inputs: u64,
    pub recovery_successes: u64,
    pub recovery_failures: u64,
    pub recovery_gaps: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TelemetryMetrics {
    pub events: EventMetrics,
    pub latency: LatencyMetrics,
}
impl EventMetrics {
    pub fn merge(&mut self, other: &Self) {
        self.output_batches = self.output_batches.saturating_add(other.output_batches);
        self.output_bytes = self.output_bytes.saturating_add(other.output_bytes);
        self.lifecycle_events = self.lifecycle_events.saturating_add(other.lifecycle_events);
        self.rendered_frames = self.rendered_frames.saturating_add(other.rendered_frames);
        self.skipped_frames = self.skipped_frames.saturating_add(other.skipped_frames);
        self.render_failures = self.render_failures.saturating_add(other.render_failures);
        self.render_recoveries = self
            .render_recoveries
            .saturating_add(other.render_recoveries);
        self.delivered_inputs = self.delivered_inputs.saturating_add(other.delivered_inputs);
        self.closed_inputs = self.closed_inputs.saturating_add(other.closed_inputs);
        self.uncertain_inputs = self.uncertain_inputs.saturating_add(other.uncertain_inputs);
        self.rejected_inputs = self.rejected_inputs.saturating_add(other.rejected_inputs);
        self.recovery_successes = self
            .recovery_successes
            .saturating_add(other.recovery_successes);
        self.recovery_failures = self
            .recovery_failures
            .saturating_add(other.recovery_failures);
        self.recovery_gaps = self.recovery_gaps.saturating_add(other.recovery_gaps);
    }
}

impl TelemetryMetrics {
    /// Merge disjoint recorder lifetimes. Repeated snapshots would double count.
    pub fn merge(&mut self, other: &Self) {
        self.events.merge(&other.events);
        self.latency.merge(&other.latency);
    }
}

/// Owner-thread recorder with a fixed trace capacity (at most 4096 events).
/// Zero disables trace retention without disabling cumulative metrics.
/// Recording events allocates nothing after construction.
pub struct Telemetry {
    metrics: TelemetryMetrics,
    trace: trace::Trace,
}

impl Telemetry {
    pub fn new(trace_capacity: usize) -> Result<Self> {
        Ok(Self {
            metrics: TelemetryMetrics::default(),
            trace: trace::Trace::new(trace_capacity)?,
        })
    }

    pub fn metrics(&self) -> TelemetryMetrics {
        self.metrics
    }

    /// Copies only retained, content-free events. Older events can have expired.
    pub fn trace(&self) -> TraceSnapshot {
        self.trace.snapshot()
    }

    pub fn record_latency(&mut self, stage: LatencyStage, duration: Duration) {
        self.metrics.latency.record(stage, duration);
    }

    pub fn record_lifecycle(&mut self, event: LifecycleEvent) {
        let count = &mut self.metrics.events.lifecycle_events;
        *count = count.saturating_add(1);
        self.trace.push(TraceKind::Lifecycle(event));
    }

    /// Supply the measured render operation duration, not a guessed display latency.
    pub fn record_render(&mut self, outcome: RenderOutcome, duration: Duration) {
        self.record_latency(LatencyStage::Render, duration);
        let metrics = &mut self.metrics.events;
        let count = match outcome {
            RenderOutcome::Presented => &mut metrics.rendered_frames,
            RenderOutcome::Skipped => &mut metrics.skipped_frames,
            RenderOutcome::Failed => &mut metrics.render_failures,
            RenderOutcome::Recovered => &mut metrics.render_recoveries,
        };
        *count = count.saturating_add(1);
        self.trace.push(TraceKind::Render(outcome));
    }

    /// Delivery describes the transport boundary, never child consumption.
    pub fn record_delivery(&mut self, outcome: DeliveryOutcome) {
        let metrics = &mut self.metrics.events;
        let count = match outcome {
            DeliveryOutcome::Delivered => &mut metrics.delivered_inputs,
            DeliveryOutcome::Closed => &mut metrics.closed_inputs,
            DeliveryOutcome::Uncertain => &mut metrics.uncertain_inputs,
            DeliveryOutcome::Rejected => &mut metrics.rejected_inputs,
        };
        *count = count.saturating_add(1);
        self.trace.push(TraceKind::Delivery(outcome));
    }

    pub fn record_recovery(&mut self, outcome: RecoveryOutcome, duration: Duration) {
        self.record_latency(LatencyStage::Recovery, duration);
        let metrics = &mut self.metrics.events;
        let count = match outcome {
            RecoveryOutcome::Restored | RecoveryOutcome::Resynchronized => {
                &mut metrics.recovery_successes
            }
            RecoveryOutcome::Rejected => &mut metrics.recovery_failures,
            RecoveryOutcome::Gap => &mut metrics.recovery_gaps,
        };
        *count = count.saturating_add(1);
        self.trace.push(TraceKind::Recovery(outcome));
    }

    fn output(&mut self, bytes: usize, delay: Duration) {
        self.metrics.events.output_batches = self.metrics.events.output_batches.saturating_add(1);
        self.metrics.events.output_bytes = self
            .metrics
            .events
            .output_bytes
            .saturating_add(bytes as u64);
        self.record_latency(LatencyStage::OutputService, delay);
    }
}

impl Default for Telemetry {
    fn default() -> Self {
        Self::new(0).expect("zero trace capacity is valid")
    }
}

/// An independent observer. Drop it to stop observation without changing the
/// primary stream sink. No payload, receipt, session ID or exit code is retained.
pub struct SessionTelemetry {
    recorder: Rc<RefCell<Telemetry>>,
    _subscription: stream::Subscription,
}

impl SessionTelemetry {
    pub fn attach(session: &mut Session, trace_capacity: usize) -> Result<Self> {
        let recorder = Rc::new(RefCell::new(Telemetry::new(trace_capacity)?));
        recorder
            .borrow_mut()
            .record_lifecycle(LifecycleEvent::Subscribed);
        let target = recorder.clone();
        let subscription = session.observe_output(move |event| {
            let mut recorder = target.borrow_mut();
            match event.data {
                stream::Data::Output(bytes) => recorder.output(bytes.len(), event.at.elapsed()),
                stream::Data::Exit(_) => recorder.record_lifecycle(LifecycleEvent::Exited),
                stream::Data::Drained => recorder.record_lifecycle(LifecycleEvent::OutputDrained),
                stream::Data::Resize(_) => recorder.record_lifecycle(LifecycleEvent::Resized),
                _ => {}
            }
        });
        Ok(Self {
            recorder,
            _subscription: subscription,
        })
    }

    pub fn metrics(&self) -> TelemetryMetrics {
        self.recorder.borrow().metrics()
    }
    pub fn trace(&self) -> TraceSnapshot {
        self.recorder.borrow().trace()
    }

    /// Record host-owned render, delivery or recovery evidence on the same recorder.
    /// Do not service the observed session inside this callback.
    pub fn record<R>(&mut self, record: impl FnOnce(&mut Telemetry) -> R) -> R {
        record(&mut self.recorder.borrow_mut())
    }
}

/// Measures admission-to-first-observed-delivery. This is an upper bound on OS
/// delivery latency. Inspect after transport notifications, never on a timer.
/// The private receipt is not included in any exported metric or trace.
pub struct InputLatency {
    receipt: InputReceipt,
    started: Instant,
    complete: bool,
}

impl InputLatency {
    /// Use the instant immediately before admission to include submission time.
    pub fn new(session: &Session, receipt: InputReceipt, started: Instant) -> Result<Self> {
        session.input_delivery(receipt)?;
        Ok(Self {
            receipt,
            started,
            complete: false,
        })
    }

    /// Records a terminal outcome once. Pending evidence records no latency.
    /// Errors and uncertainty never authorize replaying input.
    pub fn observe(
        &mut self,
        session: &Session,
        telemetry: &mut Telemetry,
    ) -> Result<InputDeliveryState> {
        let delivery = session.input_delivery(self.receipt)?;
        if !self.complete && delivery.state != InputDeliveryState::Pending {
            self.complete = true;
            telemetry.record_delivery(match delivery.state {
                InputDeliveryState::Delivered => DeliveryOutcome::Delivered,
                InputDeliveryState::Closed => DeliveryOutcome::Closed,
                InputDeliveryState::Pending => unreachable!(),
            });
            // A closed partial input has no full-delivery latency.
            if delivery.state == InputDeliveryState::Delivered {
                telemetry.record_latency(LatencyStage::InputDelivery, self.started.elapsed());
            }
        }
        Ok(delivery.state)
    }
}

#[cfg(test)]
mod tests;
