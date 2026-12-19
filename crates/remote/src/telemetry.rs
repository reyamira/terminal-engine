//! Typed, identifier-free connection evidence and bounded aggregate telemetry.
//!
//! These local snapshots grant no host access. Obtain session metrics through an
//! already-authorized owner; this module never requests broader remote grants.

use crate::{DeliveryState, Lifecycle, RouteHealth, WriterEvidence};
use serde::Serialize;
use std::time::Duration;
use terminal_engine::observability::{LifecycleEvent, Telemetry, TelemetryMetrics, TraceSnapshot};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionLifecycle {
    Connected,
    Reconnecting,
    Disconnected,
    Closed,
}

impl From<Lifecycle> for ConnectionLifecycle {
    fn from(value: Lifecycle) -> Self {
        match value {
            Lifecycle::Connected => Self::Connected,
            Lifecycle::Reconnecting => Self::Reconnecting,
            Lifecycle::Disconnected => Self::Disconnected,
            Lifecycle::Closed => Self::Closed,
        }
    }
}

/// No input UUID, session ID, device identity, payload, or request fingerprint.
#[derive(Clone, Debug, Serialize)]
pub struct CommandSnapshot {
    pub attached: bool,
    pub writer: WriterEvidence,
    pub input: Option<DeliveryState>,
}

/// An on-demand view, not an atomic transaction across connection and command state.
/// An unavailable transport snapshot does not imply disconnection.
#[derive(Clone, Debug, Serialize)]
pub struct ConnectionSnapshot {
    pub lifecycle: ConnectionLifecycle,
    pub generation: u64,
    pub transport_snapshot_available: bool,
    pub protocol_version: Option<u16>,
    pub legacy_protocol: Option<bool>,
    pub route: Option<RouteHealth>,
    /// None means another operation owns evidence, not that no input exists.
    pub commands: Option<CommandSnapshot>,
}

/// Counts transitions observed by this recorder, not all transitions since startup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NetworkMetrics {
    pub observations: u64,
    pub unavailable_snapshots: u64,
    pub transport_replacements: u64,
    pub lifecycle_transitions: u64,
    pub selected_route_changes: u64,
}

/// Counts explicitly received events, not inferred history or application recovery.
/// Missing events are counted separately; they never fabricate path transitions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TransportMetrics {
    pub events: u64,
    pub recovery_started: u64,
    pub recovery_succeeded: u64,
    pub recovery_stopped: u64,
    pub paths_opened: u64,
    pub paths_closed: u64,
    pub path_selections: u64,
    pub native_events_missed: u64,
    pub subscription_events_missed: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteTelemetrySnapshot {
    pub connection: Option<ConnectionSnapshot>,
    pub network: NetworkMetrics,
    pub metrics: TelemetryMetrics,
    pub trace: TraceSnapshot,
}

/// Feed this recorder from native lifecycle and route-health notifications.
/// No task, polling interval, network request, identity, or address is added.
/// Call `record` for host-observed delivery/recovery and measured render evidence.
pub struct RemoteTelemetry {
    recorder: Telemetry,
    connection: Option<ConnectionSnapshot>,
    network: NetworkMetrics,
    last_generation: Option<u64>,
    last_route: Option<Option<crate::RouteKind>>,
    transport: TransportMetrics,
}

impl RemoteTelemetry {
    pub fn new(trace_capacity: usize) -> crate::Result<Self> {
        Ok(Self {
            recorder: Telemetry::new(trace_capacity)?,
            connection: None,
            network: NetworkMetrics::default(),
            last_generation: None,
            last_route: None,
            transport: TransportMetrics::default(),
        })
    }

    /// Each available selected RTT is one explicit sample. RTT is a transport
    /// estimate, not input delivery latency or proof of application responsiveness.
    pub fn observe(&mut self, snapshot: ConnectionSnapshot) {
        self.network.observations = self.network.observations.saturating_add(1);
        if !snapshot.transport_snapshot_available {
            self.network.unavailable_snapshots =
                self.network.unavailable_snapshots.saturating_add(1);
        }
        if self
            .last_generation
            .is_some_and(|generation| generation != snapshot.generation)
        {
            self.network.transport_replacements =
                self.network.transport_replacements.saturating_add(1);
        }
        self.last_generation = Some(snapshot.generation);
        if self
            .connection
            .as_ref()
            .is_none_or(|previous| previous.lifecycle != snapshot.lifecycle)
        {
            if self.connection.is_some() {
                self.network.lifecycle_transitions =
                    self.network.lifecycle_transitions.saturating_add(1);
            }
            self.recorder.record_lifecycle(match snapshot.lifecycle {
                ConnectionLifecycle::Connected => LifecycleEvent::Connected,
                ConnectionLifecycle::Reconnecting => LifecycleEvent::Reconnecting,
                ConnectionLifecycle::Disconnected => LifecycleEvent::Disconnected,
                ConnectionLifecycle::Closed => LifecycleEvent::Closed,
            });
        }
        // Unavailable evidence must not create a false route-loss transition.
        if snapshot.transport_snapshot_available {
            let selected = snapshot.route.as_ref().and_then(|route| route.selected);
            if self.last_route.is_some_and(|previous| previous != selected) {
                self.network.selected_route_changes =
                    self.network.selected_route_changes.saturating_add(1);
            }
            self.last_route = Some(selected);
            if let Some(route) = snapshot.route.as_ref().filter(|route| route.connected) {
                if let Some(micros) = route.selected_rtt_micros {
                    self.recorder.record_latency(
                        terminal_engine::observability::LatencyStage::NetworkRoundTrip,
                        Duration::from_micros(micros),
                    );
                }
            }
        }
        self.connection = Some(snapshot);
    }

    /// Record a privacy-safe subscription event without inferring missed transitions.
    /// This does not replace the last on-demand connection snapshot.
    pub fn observe_transport_event(&mut self, event: &crate::TransportEvent) {
        use crate::TransportEvent;
        self.transport.events = self.transport.events.saturating_add(1);
        let counter = match event {
            TransportEvent::RecoveryStarted { .. } => &mut self.transport.recovery_started,
            TransportEvent::RecoverySucceeded { .. } => &mut self.transport.recovery_succeeded,
            TransportEvent::RecoveryStopped { .. } => &mut self.transport.recovery_stopped,
            TransportEvent::PathOpened { .. } => &mut self.transport.paths_opened,
            TransportEvent::PathClosed { .. } => &mut self.transport.paths_closed,
            TransportEvent::PathSelected { .. } => &mut self.transport.path_selections,
            TransportEvent::PathEventsLagged { missed, .. } => {
                self.transport.native_events_missed =
                    self.transport.native_events_missed.saturating_add(*missed);
                return;
            }
            TransportEvent::Lifecycle { .. } => return,
        };
        *counter = counter.saturating_add(1);
    }

    /// Supply the missed count from broadcast::error::RecvError::Lagged.
    pub fn observe_transport_lag(&mut self, missed: u64) {
        self.transport.subscription_events_missed = self
            .transport
            .subscription_events_missed
            .saturating_add(missed);
    }

    pub fn transport_metrics(&self) -> TransportMetrics {
        self.transport
    }

    /// The caller supplies evidence from an authorized owner, never remote payloads.
    pub fn record<R>(&mut self, record: impl FnOnce(&mut Telemetry) -> R) -> R {
        record(&mut self.recorder)
    }

    pub fn snapshot(&self) -> RemoteTelemetrySnapshot {
        RemoteTelemetrySnapshot {
            connection: self.connection.clone(),
            network: self.network,
            metrics: self.recorder.metrics(),
            trace: self.recorder.trace(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RouteKind;

    fn snapshot(generation: u64, selected: RouteKind) -> ConnectionSnapshot {
        ConnectionSnapshot {
            lifecycle: ConnectionLifecycle::Connected,
            generation,
            transport_snapshot_available: true,
            protocol_version: Some(1),
            legacy_protocol: Some(false),
            route: Some(RouteHealth {
                connected: true,
                selected: Some(selected),
                selected_rtt_micros: Some(700),
                ..RouteHealth::default()
            }),
            commands: Some(CommandSnapshot {
                attached: true,
                writer: WriterEvidence::Claimed,
                input: Some(DeliveryState::Accepted),
            }),
        }
    }

    #[test]
    fn unavailable_evidence_does_not_invent_route_changes() {
        let mut telemetry = RemoteTelemetry::new(4).unwrap();
        telemetry.observe(snapshot(1, RouteKind::Direct));
        let mut unavailable = snapshot(1, RouteKind::Direct);
        unavailable.transport_snapshot_available = false;
        unavailable.route = None;
        telemetry.observe(unavailable);
        telemetry.observe(snapshot(2, RouteKind::Relay));
        let report = telemetry.snapshot();
        assert_eq!(report.network.transport_replacements, 1);
        assert_eq!(report.network.selected_route_changes, 1);
        assert_eq!(report.network.unavailable_snapshots, 1);
        assert_eq!(report.metrics.latency.network_round_trip.samples, 2);
    }

    #[test]
    fn event_loss_does_not_invent_migration_or_recovery() {
        use crate::TransportEvent;
        let mut telemetry = RemoteTelemetry::new(4).unwrap();
        for event in [
            TransportEvent::RecoveryStarted { generation: 2 },
            TransportEvent::PathEventsLagged {
                generation: 2,
                missed: 6,
            },
            TransportEvent::RecoveryStopped { generation: 2 },
        ] {
            telemetry.observe_transport_event(&event);
        }
        telemetry.observe_transport_lag(3);
        let metrics = telemetry.transport_metrics();
        assert_eq!(metrics.recovery_started, 1);
        assert_eq!(metrics.recovery_stopped, 1);
        assert_eq!(metrics.recovery_succeeded, 0);
        assert_eq!(metrics.path_selections, 0);
        assert_eq!(metrics.native_events_missed, 6);
        assert_eq!(metrics.subscription_events_missed, 3);
        assert!(telemetry.snapshot().connection.is_none());
    }
}
