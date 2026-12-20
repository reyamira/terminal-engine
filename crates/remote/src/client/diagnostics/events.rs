use std::sync::atomic::Ordering;

use futures_util::StreamExt;
use iroh::endpoint::{Connection, PathEvent};
use serde::Serialize;
use tokio::sync::broadcast;

use super::super::{Client, Inner, Lifecycle, RouteKind};
use super::{PathStats, stats::route_kind};
use crate::telemetry::ConnectionLifecycle;

/// Content-free notifications. Generations identify local transport replacements only.
/// Subscribe before taking a snapshot. Events do not replay earlier history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
pub enum TransportEvent {
    Lifecycle {
        generation: u64,
        lifecycle: ConnectionLifecycle,
    },
    RecoveryStarted {
        generation: u64,
    },
    RecoverySucceeded {
        generation: u64,
    },
    /// Replacement stopped without connecting. This does not classify its cause.
    RecoveryStopped {
        generation: u64,
    },
    PathOpened {
        generation: u64,
        route: Option<RouteKind>,
    },
    PathClosed {
        generation: u64,
        route: Option<RouteKind>,
        stats: PathStats,
    },
    /// Native selection changed within one connection, including same-class migration.
    /// `previous` is None before the first observed selection, after native event loss,
    /// or when the previous transport class was custom.
    PathSelected {
        generation: u64,
        previous: Option<RouteKind>,
        selected: Option<RouteKind>,
    },
    /// Native event loss. Resample path_stats or route_health; do not infer migrations.
    PathEventsLagged {
        generation: u64,
        missed: u64,
    },
}

impl Inner {
    pub(in super::super) fn publish_lifecycle(&self, lifecycle: Lifecycle) {
        self.lifecycle.send_if_modified(|current| {
            let previous = *current;
            if previous == lifecycle {
                return false;
            }
            *current = lifecycle;
            let generation = self.generation.load(Ordering::SeqCst);
            let _ = self.transport_events.send(TransportEvent::Lifecycle {
                generation,
                lifecycle: lifecycle.into(),
            });
            if let Some(event) = recovery_event(previous, lifecycle, generation) {
                let _ = self.transport_events.send(event);
            }
            true
        });
    }
}

fn recovery_event(
    previous: Lifecycle,
    current: Lifecycle,
    generation: u64,
) -> Option<TransportEvent> {
    if current == Lifecycle::Reconnecting {
        Some(TransportEvent::RecoveryStarted { generation })
    } else if previous == Lifecycle::Reconnecting {
        Some(if current == Lifecycle::Connected {
            TransportEvent::RecoverySucceeded { generation }
        } else {
            TransportEvent::RecoveryStopped { generation }
        })
    } else {
        None
    }
}

impl Client {
    /// Bounded, privacy-safe events survive disconnect and reconnect.
    /// On RecvError::Lagged, resample telemetry/path_stats instead of assuming continuity.
    /// Dropping the client closes this stream. `Closed` marks permanent explicit close.
    pub fn subscribe_transport_events(&self) -> broadcast::Receiver<TransportEvent> {
        self.inner.transport_events.subscribe()
    }

    pub(in super::super) fn monitor_paths(&self, connection: Connection) {
        let mut events = connection.path_events();
        // Observe selection history only from events. A snapshot can overlap queued events.
        let mut selected = None;
        let generation = self.generation();
        let sender = self.inner.transport_events.clone();
        let closed = self.inner.closed.clone();
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    biased;
                    _ = closed.cancelled() => return,
                    event = events.next() => match event {
                        Some(event) => event,
                        None => return,
                    },
                };
                let event = match event {
                    PathEvent::Opened { remote_addr, .. } => TransportEvent::PathOpened {
                        generation,
                        route: route_kind(&remote_addr),
                    },
                    PathEvent::Closed {
                        remote_addr,
                        last_stats,
                        ..
                    } => TransportEvent::PathClosed {
                        generation,
                        route: route_kind(&remote_addr),
                        stats: PathStats::from_native(last_stats.as_ref()),
                    },
                    PathEvent::Selected { remote_addr, .. } => {
                        select_path(&mut selected, generation, route_kind(&remote_addr))
                    }
                    PathEvent::Lagged { missed, .. } => {
                        selected = None;
                        TransportEvent::PathEventsLagged { generation, missed }
                    }
                    _ => continue,
                };
                let _ = sender.send(event);
            }
        });
    }
}

fn select_path(
    selected: &mut Option<RouteKind>,
    generation: u64,
    route: Option<RouteKind>,
) -> TransportEvent {
    let previous = *selected;
    *selected = route;
    TransportEvent::PathSelected {
        generation,
        previous,
        selected: route,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_recovery_never_claims_success_or_a_failure_cause() {
        for lifecycle in [Lifecycle::Disconnected, Lifecycle::Closed] {
            assert_eq!(
                recovery_event(Lifecycle::Reconnecting, lifecycle, 7),
                Some(TransportEvent::RecoveryStopped { generation: 7 }),
            );
        }
        assert_eq!(
            recovery_event(Lifecycle::Reconnecting, Lifecycle::Connected, 8),
            Some(TransportEvent::RecoverySucceeded { generation: 8 }),
        );
        assert_eq!(
            recovery_event(Lifecycle::Connected, Lifecycle::Disconnected, 8),
            None
        );
    }

    #[test]
    fn same_class_selection_changes_remain_visible_without_exposing_path_ids() {
        let mut selected = Some(RouteKind::Direct);
        assert_eq!(
            select_path(&mut selected, 4, Some(RouteKind::Direct)),
            TransportEvent::PathSelected {
                generation: 4,
                previous: Some(RouteKind::Direct),
                selected: Some(RouteKind::Direct),
            },
        );
        selected = None;
        assert_eq!(
            select_path(&mut selected, 4, Some(RouteKind::Relay)),
            TransportEvent::PathSelected {
                generation: 4,
                previous: None,
                selected: Some(RouteKind::Relay),
            },
        );
    }

    #[test]
    fn closed_path_serialization_contains_only_safe_measurements() {
        let private_relay = "https://private-relay.invalid";
        let remote = iroh::TransportAddr::Relay(private_relay.parse().unwrap());
        let event = TransportEvent::PathClosed {
            generation: 3,
            route: route_kind(&remote),
            stats: PathStats {
                lost_packets: 2,
                ..PathStats::default()
            },
        };
        let json = serde_json::to_value(event).unwrap();
        assert!(!json.to_string().contains(private_relay));
        assert_eq!(json["event"], "path_closed");
        assert_eq!(json["route"], "relay");
        assert_eq!(json["stats"]["lost_packets"], 2);
        for key in ["id", "remote_addr", "local_addr", "error", "url"] {
            assert!(json.get(key).is_none());
            assert!(json["stats"].get(key).is_none());
        }
    }
}
