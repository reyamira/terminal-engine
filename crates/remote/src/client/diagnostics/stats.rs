use iroh::{Endpoint, TransportAddr, Watcher, endpoint::Connection};
use serde::Serialize;

use super::super::{RouteHealth, RouteKind};

/// One open path, without its identifier, local address, peer address, or relay URL.
/// Array order is not a stable path identity. Counters belong to this path only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PathSnapshot {
    /// None denotes a custom transport, not an unavailable path.
    pub route: Option<RouteKind>,
    pub selected: bool,
    pub stats: PathStats,
}

/// Native QUIC measurements, not application latency or delivery receipts.
/// Byte counts exclude UDP/IP headers. Sent/lost packet counts include probes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PathStats {
    pub rtt_micros: u64,
    pub sent_datagrams: u64,
    pub received_datagrams: u64,
    pub sent_udp_bytes: u64,
    pub received_udp_bytes: u64,
    pub sent_packets: u64,
    pub sent_bytes: u64,
    pub lost_packets: u64,
    pub lost_bytes: u64,
    pub congestion_window_bytes: u64,
    pub bandwidth_estimate_bps: Option<u64>,
    pub congestion_events: u64,
    pub black_holes_detected: u64,
    pub mtu: u16,
}

impl From<&iroh::endpoint::PathStats> for PathStats {
    fn from(stats: &iroh::endpoint::PathStats) -> Self {
        Self {
            rtt_micros: micros(stats.rtt),
            sent_datagrams: stats.udp_tx.datagrams,
            received_datagrams: stats.udp_rx.datagrams,
            sent_udp_bytes: stats.udp_tx.bytes,
            received_udp_bytes: stats.udp_rx.bytes,
            sent_packets: stats.sent_packets,
            sent_bytes: stats.sent_bytes,
            lost_packets: stats.lost_packets,
            lost_bytes: stats.lost_bytes,
            congestion_window_bytes: stats.cwnd,
            bandwidth_estimate_bps: stats.bandwidth_estimate,
            congestion_events: stats.congestion_events,
            black_holes_detected: stats.black_holes_detected,
            mtu: stats.current_mtu,
        }
    }
}

pub(super) fn path_snapshots(connection: &Connection) -> Vec<PathSnapshot> {
    connection
        .paths()
        .iter()
        .map(|path| PathSnapshot {
            route: route_kind(path.remote_addr()),
            selected: connection.close_reason().is_none() && path.is_selected(),
            stats: PathStats::from(&path.stats()),
        })
        .collect()
}

pub(super) fn route_kind(address: &TransportAddr) -> Option<RouteKind> {
    if address.is_ip() {
        Some(RouteKind::Direct)
    } else if address.is_relay() {
        Some(RouteKind::Relay)
    } else {
        None
    }
}

pub(super) fn route_snapshot(endpoint: &Endpoint, connection: Option<&Connection>) -> RouteHealth {
    let relays = endpoint.home_relay_status().get();
    let mut health = RouteHealth {
        connected: connection.is_some_and(|connection| connection.close_reason().is_none()),
        home_relays: relays.len(),
        connected_home_relays: relays.iter().filter(|relay| relay.is_connected()).count(),
        failed_home_relays: relays
            .iter()
            .filter(|relay| relay.last_error().is_some())
            .count(),
        ..RouteHealth::default()
    };
    if let Some(connection) = connection {
        for path in connection.paths().iter() {
            health.direct_paths += usize::from(path.is_ip());
            health.relay_paths += usize::from(path.is_relay());
            if health.connected && path.is_selected() {
                health.selected = route_kind(path.remote_addr());
                health.selected_rtt_micros = Some(micros(path.rtt()));
            }
        }
    }
    health
}

fn micros(duration: std::time::Duration) -> u64 {
    duration.as_micros().min(u64::MAX as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_counters_keep_units_and_saturate_large_durations() {
        let mut native = iroh::endpoint::PathStats::default();
        native.rtt = std::time::Duration::MAX;
        native.udp_tx.bytes = 900;
        native.udp_rx.datagrams = 3;
        native.sent_bytes = 800;
        native.lost_packets = 2;
        native.bandwidth_estimate = None;
        let stats = PathStats::from(&native);
        assert_eq!(stats.rtt_micros, u64::MAX);
        assert_eq!(stats.sent_udp_bytes, 900);
        assert_eq!(stats.sent_bytes, 800);
        assert_eq!(stats.received_datagrams, 3);
        assert_eq!(stats.lost_packets, 2);
        assert_eq!(stats.bandwidth_estimate_bps, None);
    }
}
