use std::net::{Ipv4Addr, SocketAddr};

use super::*;

const TEST_DEADLINE: Duration = Duration::from_secs(8);

fn loopback(endpoint: &Endpoint) -> SocketAddr {
    let port = endpoint
        .bound_sockets()
        .into_iter()
        .find(|addr| addr.is_ipv4())
        .expect("IPv4 socket")
        .port();
    (Ipv4Addr::LOCALHOST, port).into()
}

async fn pair(
    server: &Endpoint,
    client: &Endpoint,
    addr: EndpointAddr,
) -> (Connection, Connection) {
    tokio::time::timeout(TEST_DEADLINE, async {
        let (outgoing, incoming) = tokio::join!(dial(client, addr), async {
            accept(server.accept().await.expect("incoming connection")).await
        });
        (outgoing.unwrap(), incoming.unwrap())
    })
    .await
    .expect("local handshake deadline")
}

#[tokio::test]
async fn direct_transport_authenticates_and_delivers_large_finished_reply() {
    let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let client = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let (outgoing, incoming) = pair(
        &server,
        &client,
        EndpointAddr::from(server.id()).with_ip_addr(loopback(&server)),
    )
    .await;
    assert_eq!(outgoing.remote_id(), server.id());
    assert_eq!(incoming.remote_id(), client.id());
    assert!(outgoing.paths().iter().any(|path| path.is_ip()));
    assert!(!outgoing.paths().iter().any(|path| path.is_relay()));
    assert!(is_terminal_alpn(incoming.alpn()));

    let mut request = open(&outgoing).await.unwrap();
    send(&mut request, &"request").await.unwrap();
    let mut response = accept_stream(&incoming).await.unwrap();
    assert_eq!(receive::<String>(&mut response).await.unwrap(), "request");
    // The server request cap must not limit replies. Dropping a one-shot server
    // stream must finish its response instead of resetting queued data.
    let reply = "x".repeat(REQUEST_FRAME + 1);
    send(&mut response, &reply).await.unwrap();
    drop(response);
    assert_eq!(receive::<String>(&mut request).await.unwrap(), reply);
    drop(request);
    outgoing.close(0u32.into(), b"done");
    tokio::join!(server.close(), client.close());
}

#[tokio::test]
async fn cancelled_client_stream_interrupts_the_server_request_direction() {
    let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let client = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let (outgoing, incoming) = pair(
        &server,
        &client,
        EndpointAddr::from(server.id()).with_ip_addr(loopback(&server)),
    )
    .await;
    let mut request = open(&outgoing).await.unwrap();
    send(&mut request, &"watch").await.unwrap();
    let mut response = accept_stream(&incoming).await.unwrap();
    assert_eq!(receive::<String>(&mut response).await.unwrap(), "watch");
    drop(request);
    let result = tokio::time::timeout(TEST_DEADLINE, receive::<String>(&mut response))
        .await
        .expect("cancelled stream was not reset");
    assert!(matches!(result, Err(Error::Disconnected(_))));
    // Cancelling a standalone operation must not close the command connection.
    assert!(incoming.close_reason().is_none());
    drop(response);
    outgoing.close(0u32.into(), b"done");
    tokio::join!(server.close(), client.close());
}

#[tokio::test]
async fn request_frame_boundaries_remain_protocol_specific() {
    let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let client = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let (outgoing, incoming) = pair(
        &server,
        &client,
        EndpointAddr::from(server.id()).with_ip_addr(loopback(&server)),
    )
    .await;
    tokio::time::timeout(TEST_DEADLINE, async {
        for execution in [false, true] {
            let limit = if execution {
                crate::execution::REQUEST_FRAME
            } else {
                REQUEST_FRAME
            };
            for extra in [0, 1] {
                let mut request = open(&outgoing).await.unwrap();
                // Include both JSON string delimiters in the exact frame length.
                let payload = "x".repeat(limit - 2 + extra);
                send(&mut request, &payload).await.unwrap();
                let mut response = if execution {
                    accept_stream_with_limit(&incoming, limit).await.unwrap()
                } else {
                    accept_stream(&incoming).await.unwrap()
                };
                let result = receive::<String>(&mut response).await;
                if extra == 0 {
                    assert_eq!(result.unwrap(), payload);
                } else {
                    assert!(matches!(result, Err(Error::Invalid(_))));
                }
            }
        }
    })
    .await
    .expect("request frame boundary deadline");
    outgoing.close(0u32.into(), b"done");
    tokio::join!(server.close(), client.close());
}

#[tokio::test]
async fn endpoint_refuses_unconfigured_relays_and_identity_only_lookup() {
    for policy in [
        NetworkPolicy::default(),
        NetworkPolicy {
            failover: FailoverPolicy::Fast,
        },
        NetworkPolicy {
            failover: FailoverPolicy::Custom {
                heartbeat: Duration::from_secs(1),
                idle_timeout: Duration::from_secs(4),
            },
        },
    ] {
        let endpoint = Network::direct(SecretKey::generate())
            .bind_with_policy(policy)
            .await
            .unwrap();
        let peer = SecretKey::generate().public();
        let relay = "http://127.0.0.1:9".parse().unwrap();
        // The endpoint must enforce relay policy under every transport policy.
        assert!(
            endpoint
                .connect(EndpointAddr::from(peer).with_relay_url(relay), ALPN)
                .await
                .is_err()
        );
        assert!(matches!(
            dial(&endpoint, EndpointAddr::from(peer)).await,
            Err(Error::Invalid(_))
        ));
        assert!(endpoint.addr().relay_urls().next().is_none());
        endpoint.close().await;
    }
}

#[tokio::test]
async fn local_self_hosted_relay_connects_and_discovers_a_direct_path() {
    let mut config = iroh_relay::server::ServerConfig::default();
    config.relay = Some(iroh_relay::server::RelayConfig::new((
        Ipv4Addr::LOCALHOST,
        0,
    )));
    let relay = iroh_relay::server::Server::spawn(config).await.unwrap();
    let url: RelayUrl = format!("http://{}", relay.http_addr().unwrap())
        .parse()
        .unwrap();
    let server = Network {
        secret: SecretKey::generate(),
        relays: vec![url.clone()],
    }
    .bind()
    .await
    .unwrap();
    let client = Network {
        secret: SecretKey::generate(),
        relays: vec![url.clone()],
    }
    .bind()
    .await
    .unwrap();
    // Give peers a deterministic local path to discover through Iroh's
    // authenticated address exchange, without publishing to any lookup service.
    server.add_external_addr(loopback(&server)).await;
    client.add_external_addr(loopback(&client)).await;
    tokio::time::timeout(TEST_DEADLINE, async {
        tokio::join!(server.online(), client.online());
    })
    .await
    .expect("local relay registration deadline");
    let (outgoing, incoming) = pair(
        &server,
        &client,
        EndpointAddr::from(server.id()).with_relay_url(url.clone()),
    )
    .await;
    assert!(outgoing.paths().iter().any(|path| {
        path.is_relay() && path.remote_addr() == &TransportAddr::Relay(url.clone())
    }));
    let mut paths = outgoing.paths_stream();
    tokio::time::timeout(TEST_DEADLINE, async {
        loop {
            let snapshot = paths.next().await.expect("connection paths ended");
            if snapshot
                .iter()
                .any(|path| path.is_ip() && path.is_selected())
            {
                break;
            }
        }
    })
    .await
    .expect("direct path migration deadline");
    drop(paths);

    let mut request = open(&outgoing).await.unwrap();
    send(&mut request, &"after migration").await.unwrap();
    let mut response = accept_stream(&incoming).await.unwrap();
    assert_eq!(
        receive::<String>(&mut response).await.unwrap(),
        "after migration"
    );
    send(&mut response, &"same connection").await.unwrap();
    drop(response);
    assert_eq!(
        receive::<String>(&mut request).await.unwrap(),
        "same connection"
    );
    drop(request);
    outgoing.close(0u32.into(), b"done");
    tokio::join!(server.close(), client.close());
    relay.shutdown().await.unwrap();
}

#[tokio::test]
async fn direct_restoration_keeps_the_authenticated_connection_and_streams() {
    let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let client = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let (outgoing, incoming) = pair(
        &server,
        &client,
        EndpointAddr::from(server.id()).with_ip_addr(loopback(&server)),
    )
    .await;
    let original_binding = binding(&outgoing).unwrap();
    let mut request = open(&outgoing).await.unwrap();
    send(&mut request, &"before refresh").await.unwrap();
    let mut response = accept_stream(&incoming).await.unwrap();
    assert_eq!(
        receive::<String>(&mut response).await.unwrap(),
        "before refresh"
    );

    assert!(matches!(
        restore_direct(&client, &outgoing, Duration::ZERO).await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        restore_direct(&client, &outgoing, TEST_DEADLINE)
            .await
            .unwrap(),
        DirectRestoration::Direct,
    );
    assert_eq!(binding(&outgoing).unwrap(), original_binding);
    send(&mut request, &"after refresh").await.unwrap();
    assert_eq!(
        receive::<String>(&mut response).await.unwrap(),
        "after refresh"
    );
    drop((request, response));
    outgoing.close(0u32.into(), b"done");
    assert!(
        restore_direct(&client, &outgoing, TEST_DEADLINE)
            .await
            .is_err()
    );
    tokio::join!(server.close(), client.close());
    assert!(network_change(&client).await.is_err());
}

#[tokio::test]
async fn relay_only_restoration_timeout_keeps_the_working_stream() {
    let mut config = iroh_relay::server::ServerConfig::default();
    config.relay = Some(iroh_relay::server::RelayConfig::new((
        Ipv4Addr::LOCALHOST,
        0,
    )));
    let relay = iroh_relay::server::Server::spawn(config).await.unwrap();
    let url: RelayUrl = format!("http://{}", relay.http_addr().unwrap())
        .parse()
        .unwrap();
    let bind = || {
        Network {
            secret: SecretKey::generate(),
            relays: vec![url.clone()],
        }
        .builder(&TERMINAL_PROTOCOLS, false, NetworkPolicy::default())
        .unwrap()
        .clear_ip_transports()
        .bind()
    };
    let (server, client) = tokio::join!(bind(), bind());
    let (server, client) = (server.unwrap(), client.unwrap());
    tokio::time::timeout(TEST_DEADLINE, async {
        tokio::join!(server.online(), client.online());
    })
    .await
    .expect("local relay registration deadline");
    let (outgoing, incoming) = pair(
        &server,
        &client,
        EndpointAddr::from(server.id()).with_relay_url(url),
    )
    .await;
    let original_binding = binding(&outgoing).unwrap();
    let mut request = open(&outgoing).await.unwrap();
    send(&mut request, &"before deadline").await.unwrap();
    let mut response = accept_stream(&incoming).await.unwrap();
    assert_eq!(
        receive::<String>(&mut response).await.unwrap(),
        "before deadline"
    );
    assert_eq!(
        restore_direct(&client, &outgoing, Duration::from_millis(10))
            .await
            .unwrap(),
        DirectRestoration::TimedOut,
    );
    assert_eq!(binding(&outgoing).unwrap(), original_binding);
    send(&mut request, &"after deadline").await.unwrap();
    assert_eq!(
        receive::<String>(&mut response).await.unwrap(),
        "after deadline"
    );
    drop((request, response));
    outgoing.close(0u32.into(), b"done");
    tokio::join!(server.close(), client.close());
    relay.shutdown().await.unwrap();
}
