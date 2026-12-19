use super::*;
use crate::{Access, Client, Host, Launch, Lifecycle, Request, Response, Server};
use std::{collections::HashMap, process::Command};
use tokio::sync::watch;

#[tokio::test]
async fn queued_platform_events_preserve_healthy_authority_and_restore_closed_links_read_only() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let key = SecretKey::generate();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            Host::new(vec![Launch {
                command: Command::new("/bin/cat"),
                options: Default::default(),
                history: None,
            }])
            .unwrap(),
            HashMap::from([(key.public(), Access::ALL)]),
            None,
        )
        .await
        .unwrap();
        let client = Client::connect(Network::direct(key), server.addr())
            .await
            .unwrap();
        let Response::Sessions(sessions) = client.call(Request::List).await.unwrap() else {
            panic!("expected sessions");
        };
        client
            .call(Request::Attach {
                session: sessions[0],
            })
            .await
            .unwrap();
        client.call(Request::Claim).await.unwrap();
        let generation = client.generation();

        let (events, notifications) = watch::channel(NetworkEvent::Changed);
        events.send_replace(NetworkEvent::Changed);
        events.send_replace(NetworkEvent::Wake);
        drop(events);
        // Sender closure must not discard the last unconsumed platform event.
        client.follow_network_changes(notifications).await.unwrap();
        server.resume().await.unwrap();
        assert_eq!(client.generation(), generation);
        assert_eq!(client.lifecycle(), Lifecycle::Connected);
        assert_eq!(
            client.restore_direct(Duration::from_secs(1)).await.unwrap(),
            DirectRestoration::Direct,
        );
        assert_eq!(client.generation(), generation);
        assert!(matches!(
            client
                .call(Request::Resize {
                    columns: 81,
                    rows: 25
                })
                .await
                .unwrap(),
            Response::Ok,
        ));

        client.disconnect().await;
        let (events, notifications) = watch::channel(NetworkEvent::Wake);
        events.send_replace(NetworkEvent::Changed);
        drop(events);
        client.follow_network_changes(notifications).await.unwrap();
        assert_ne!(client.generation(), generation);
        assert_eq!(client.lifecycle(), Lifecycle::Connected);
        assert!(matches!(
            client.call(Request::Sync { since: None }).await.unwrap(),
            Response::Update(_),
        ));
        assert!(
            client
                .call(Request::Resize {
                    columns: 82,
                    rows: 25
                })
                .await
                .is_err()
        );

        let (events, notifications) = watch::channel(NetworkEvent::Changed);
        events.send_replace(NetworkEvent::Wake);
        drop(events);
        server.follow_network_changes(notifications).await.unwrap();
        client.close().await;
        let (_events, notifications) = watch::channel(NetworkEvent::Changed);
        client.follow_network_changes(notifications).await.unwrap();
        server.shutdown().await;
    })
    .await
    .expect("platform event recovery deadline");
}

#[tokio::test]
async fn custom_protocol_policy_does_not_enable_terminal_or_public_routes() {
    const CUSTOM: &[u8] = b"terminal-engine/test/private";
    let endpoint = Network::direct(SecretKey::generate())
        .bind_protocol_with_policy(
            CUSTOM,
            NetworkPolicy {
                failover: FailoverPolicy::Fast,
            },
        )
        .await
        .unwrap();
    let peer = SecretKey::generate().public();
    for alpn in [CUSTOM, ALPN] {
        assert!(
            endpoint
                .connect(EndpointAddr::from(peer), alpn)
                .await
                .is_err()
        );
        assert!(
            endpoint
                .connect(
                    EndpointAddr::from(peer).with_relay_url("http://127.0.0.1:9".parse().unwrap()),
                    alpn,
                )
                .await
                .is_err()
        );
    }
    let peer_endpoint = Network::direct(SecretKey::generate())
        .bind_protocol(CUSTOM)
        .await
        .unwrap();
    let peer_addr = EndpointAddr::from(peer_endpoint.id()).with_ip_addr(
        (
            std::net::Ipv4Addr::LOCALHOST,
            peer_endpoint
                .bound_sockets()
                .into_iter()
                .find(|addr| addr.is_ipv4())
                .unwrap()
                .port(),
        )
            .into(),
    );
    let (outgoing, incoming) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(endpoint.connect(peer_addr, CUSTOM), async {
            peer_endpoint.accept().await.unwrap().await
        },)
    })
    .await
    .expect("custom protocol handshake deadline");
    let (outgoing, incoming) = (outgoing.unwrap(), incoming.unwrap());
    assert_eq!(incoming.alpn(), CUSTOM);
    outgoing.close(0u32.into(), b"done");
    peer_endpoint.close().await;
    let addr = EndpointAddr::from(peer).with_ip_addr((std::net::Ipv4Addr::LOCALHOST, 9).into());
    assert!(endpoint.connect(addr, ALPN).await.is_err());
    assert!(endpoint.addr().relay_urls().next().is_none());
    endpoint.close().await;
}

#[cfg(feature = "device")]
#[tokio::test]
async fn device_transport_policy_keeps_discovery_private() {
    let endpoint = Network::direct(SecretKey::generate())
        .bind_device_with_policy(
            &crate::device::discovery::Discovery::default(),
            NetworkPolicy {
                failover: FailoverPolicy::Fast,
            },
        )
        .await
        .unwrap();
    let peer = SecretKey::generate().public();
    // An empty discovery configuration must not acquire a public lookup service.
    assert!(
        tokio::time::timeout(
            Duration::from_secs(1),
            endpoint.connect(EndpointAddr::from(peer), ALPN)
        )
        .await
        .expect("unconfigured lookup must fail locally")
        .is_err()
    );
    assert!(endpoint.addr().relay_urls().next().is_none());
    endpoint.close().await;
}
