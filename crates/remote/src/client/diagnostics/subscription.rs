use futures_util::StreamExt;
use iroh::{
    Endpoint, Watcher,
    endpoint::{Connection, PathEventStream},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{
    super::{Client, RouteHealth},
    stats::route_snapshot,
};

impl Client {
    /// Event-driven route snapshots across disconnect, replacement, and recovery.
    /// This can start while disconnected. Close/drop ends the subscription.
    /// Like all watch channels, slow receivers see the latest state, not every event.
    pub fn subscribe_continuous_route_health(&self) -> watch::Receiver<RouteHealth> {
        let transport = self.inner.transport.subscribe();
        let endpoint = self.inner.endpoint.clone();
        let (sender, receiver) =
            watch::channel(route_snapshot(&endpoint, transport.borrow().as_ref()));
        tokio::spawn(monitor(
            endpoint,
            transport,
            self.inner.closed.clone(),
            sender,
        ));
        receiver
    }
}

async fn monitor(
    endpoint: Endpoint,
    mut transport: watch::Receiver<Option<Connection>>,
    closed: CancellationToken,
    sender: watch::Sender<RouteHealth>,
) {
    let mut relays = endpoint.home_relay_status();
    let mut connection = transport.borrow_and_update().clone();
    // Subscribe before resampling so changes before the first task poll are included.
    let mut paths = connection.as_ref().map(Connection::path_events);
    let mut connection_closed = false;
    loop {
        publish(&sender, route_snapshot(&endpoint, connection.as_ref()));
        tokio::select! {
            biased;
            _ = closed.cancelled() => break,
            _ = sender.closed() => return,
            _ = endpoint.closed() => break,
            update = transport.changed() => {
                if update.is_err() { break; }
                connection = transport.borrow_and_update().clone();
                paths = connection.as_ref().map(Connection::path_events);
                connection_closed = false;
            },
            _ = async { connection.as_ref().unwrap().closed().await },
                if connection.is_some() && !connection_closed => {
                    connection_closed = true;
                },
            event = next_path_event(&mut paths) => {
                if event.is_none() {
                    paths = None;
                }
            },
            update = relays.updated() => {
                if update.is_err() { break; }
            },
        }
    }
    let mut health = route_snapshot(&endpoint, None);
    health.connected = false;
    publish(&sender, health);
}

async fn next_path_event(paths: &mut Option<PathEventStream>) -> Option<iroh::endpoint::PathEvent> {
    match paths {
        Some(paths) => paths.next().await,
        None => std::future::pending().await,
    }
}

fn publish(sender: &watch::Sender<RouteHealth>, health: RouteHealth) {
    sender.send_if_modified(|previous| {
        if *previous == health {
            return false;
        }
        *previous = health;
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Access, EndpointAddr, Host, Network, SecretKey, Server, TransportEvent};
    use std::{
        net::{Ipv4Addr, SocketAddr},
        sync::Arc,
        time::Duration,
    };

    #[tokio::test]
    async fn continuous_routes_and_events_survive_reconnect_without_resubscribing() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
            let key = SecretKey::generate();
            let server = Server::on_shared_endpoint(
                endpoint.clone(),
                Arc::new(Host::new(Vec::new()).unwrap()),
                [(key.public(), Access::ALL)].into(),
                None,
            )
            .unwrap();
            let port = endpoint
                .bound_sockets()
                .into_iter()
                .find(|address| address.is_ipv4())
                .unwrap()
                .port();
            let address = EndpointAddr::from(endpoint.id())
                .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
            let client = Client::connect(Network::direct(key), address)
                .await
                .unwrap();
            let mut continuous = client.subscribe_continuous_route_health();
            let mut legacy = client.subscribe_route_health().await.unwrap();
            let mut events = client.subscribe_transport_events();
            client.disconnect().await;
            continuous
                .wait_for(|health| !health.connected)
                .await
                .unwrap();
            legacy.wait_for(|health| !health.connected).await.unwrap();
            assert!(legacy.changed().await.is_err());
            client.reconnect().await.unwrap();
            continuous
                .wait_for(|health| health.connected)
                .await
                .unwrap();
            let generation = client.generation();
            let mut started = false;
            loop {
                match events.recv().await.unwrap() {
                    TransportEvent::RecoveryStarted {
                        generation: observed,
                    } if observed == generation => {
                        started = true;
                    }
                    TransportEvent::RecoverySucceeded {
                        generation: observed,
                    } if observed == generation => {
                        assert!(
                            started,
                            "recovery phases must not coalesce like watch snapshots"
                        );
                        break;
                    }
                    _ => {}
                }
            }
            let stats = client.path_stats().await.unwrap();
            assert!(stats.iter().any(|path| path.selected));
            let json = serde_json::to_string(&stats).unwrap();
            assert!(!json.contains(&endpoint.id().to_string()));
            for address in endpoint.addr().ip_addrs() {
                assert!(!json.contains(&address.to_string()));
            }
            client.close().await;
            continuous
                .wait_for(|health| !health.connected)
                .await
                .unwrap();
            assert!(continuous.changed().await.is_err());
            server.shutdown().await;
            endpoint.close().await;
        })
        .await
        .expect("local reconnect must complete within its test deadline");
    }
}
