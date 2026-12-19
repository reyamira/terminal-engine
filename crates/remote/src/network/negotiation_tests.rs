use super::*;
use crate::{Client, Host, Request, Response, Server, protocol::Negotiation};
use std::net::{Ipv4Addr, SocketAddr};

fn loopback(endpoint: &Endpoint) -> EndpointAddr {
    let port = endpoint
        .bound_sockets()
        .into_iter()
        .find(|addr| addr.is_ipv4())
        .unwrap()
        .port();
    EndpointAddr::from(endpoint.id()).with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
}

#[test]
fn incompatible_ranges_and_unavailable_operations_fail_before_dispatch() {
    for (minimum, maximum) in [(3, 4), (0, 1), (3, 2)] {
        assert!(
            Negotiation {
                minimum,
                maximum,
                engine_errors: true,
                remote_errors: true,
                session_images: true,
            }
            .select(crate::Capabilities::native(false))
            .is_err()
        );
    }
    let selected = Negotiation {
        minimum: 1,
        maximum: 3,
        engine_errors: true,
        remote_errors: true,
        session_images: false,
    }
    .select(crate::Capabilities::native(false))
    .unwrap();
    assert_eq!(selected.version, crate::PROTOCOL_VERSION);
    assert!(!selected.capabilities.supports(crate::images::OPERATION));
    assert!(
        selected
            .preflight(&Request::Upload {
                name: "private".into(),
                offset: 0,
                bytes: vec![1],
                finish: true,
            })
            .is_err()
    );
    assert!(selected.preflight(&Request::List).is_ok());
    assert!(selected.preflight(&Request::Semantic).is_ok());
    assert!(
        selected
            .preflight(&Request::SemanticWatch { since: None })
            .is_ok()
    );
    assert!(
        crate::NegotiatedProtocol::legacy()
            .preflight(&Request::SemanticWatch { since: None })
            .is_err()
    );
    assert!(
        crate::NegotiatedProtocol::legacy()
            .preflight(&Request::Semantic)
            .is_err()
    );
    assert!(selected.preflight(&Request::Collaboration).is_ok());
    assert!(
        crate::NegotiatedProtocol::legacy()
            .preflight(&Request::Collaboration)
            .is_err()
    );
    assert!(
        crate::NegotiatedProtocol::legacy()
            .require("artifact_blobs")
            .is_err()
    );
    for request in [
        Request::Paste {
            id: crate::Uuid::new_v4(),
            bytes: b"approved".to_vec(),
            approved: true,
            bracketed: false,
        },
        Request::Mouse {
            id: crate::Uuid::new_v4(),
            event: terminal_engine::MouseInput {
                action: "press".into(),
                button: "left".into(),
                column: 0,
                row: 0,
                column_fraction: 0.5,
                row_fraction: 0.5,
                modifiers: 0,
            },
        },
        Request::Focus {
            id: crate::Uuid::new_v4(),
            focused: true,
        },
    ] {
        assert!(selected.preflight(&request).is_ok());
        assert!(
            crate::NegotiatedProtocol::legacy()
                .preflight(&request)
                .is_err()
        );
        assert!(request.authorize(crate::Access::READ_ONLY, None).is_err());
        assert!(!request.is_safe_read());
    }
    let capabilities: crate::Capabilities =
        serde_json::from_str(r#"{"operations":["future_extension","physical_key"]}"#).unwrap();
    assert!(capabilities.supports("future_extension"));
    for operation in ["engine_errors", "remote_errors"] {
        let old: Negotiation = serde_json::from_str(r#"{"minimum":2,"maximum":2}"#).unwrap();
        assert!(
            !old.select(crate::Capabilities::native(false))
                .unwrap()
                .capabilities
                .supports(operation)
        );
        assert!(
            Negotiation::current()
                .select(crate::Capabilities::native(false))
                .unwrap()
                .capabilities
                .supports(operation)
        );
        assert!(
            !crate::NegotiatedProtocol::legacy()
                .capabilities
                .supports(operation)
        );
    }
    for (engine_errors, remote_errors) in [(false, true), (true, false)] {
        let selected = Negotiation {
            engine_errors,
            remote_errors,
            ..Negotiation::current()
        }
        .select(crate::Capabilities::native(false))
        .unwrap();
        assert_eq!(
            selected.capabilities.supports("engine_errors"),
            engine_errors
        );
        assert_eq!(
            selected.capabilities.supports("remote_errors"),
            remote_errors
        );
    }
}

#[tokio::test]
async fn setup_retries_transport_loss_but_preserves_authenticated_rejections() {
    let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let client = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let address = loopback(&server);
    let reject = async |code: u32| {
        let connection = accept(server.accept().await.unwrap()).await.unwrap();
        // Wait for setup to be in flight, rather than racing the handshake.
        let mut wire = accept_stream(&connection).await.unwrap();
        receive::<Opening>(&mut wire).await.unwrap();
        connection.close(code.into(), b"closed");
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let (result, ()) =
            tokio::join!(Client::connect_on(client.clone(), address.clone()), async {
                reject(0).await;
                reject(DENIED_CLOSE).await;
            });
        assert!(matches!(result, Err(Error::Denied)));
        let (result, ()) = tokio::join!(
            Client::connect_on(client.clone(), address),
            reject(INVALID_CLOSE)
        );
        assert!(matches!(result, Err(Error::Invalid(_))));
    })
    .await
    .expect("permanent setup errors must stop retries");
    tokio::join!(client.close(), server.close());
}

#[tokio::test]
async fn negotiated_preflight_preserves_command_stream_and_redacts_routes() {
    let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
    let key = SecretKey::generate();
    let host = std::sync::Arc::new(Host::new(Vec::new()).unwrap());
    let server = Server::on_shared_endpoint(
        endpoint.clone(),
        host.clone(),
        [(key.public(), crate::Access::ALL)].into(),
        None,
    )
    .unwrap();
    let client = Client::connect(Network::direct(key), loopback(&endpoint))
        .await
        .unwrap();
    let protocol = client.negotiated_protocol().await.unwrap();
    assert!(!protocol.legacy);
    assert!(!protocol.capabilities.supports("files"));
    assert!(matches!(
        server
            .withdraw_failed_relay(&"http://127.0.0.1:9".parse().unwrap())
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        client
            .call(Request::Upload {
                name: "unavailable".into(),
                offset: 0,
                bytes: vec![1],
                finish: true,
            })
            .await,
        Err(Error::Engine(error)) if error.kind() == terminal_engine::ErrorKind::Unsupported
    ));
    assert!(matches!(
        client.call(Request::List).await.unwrap(),
        Response::Sessions(_)
    ));
    let diagnostic = client.diagnostics().await.to_string();
    assert!(!diagnostic.contains(&endpoint.id().to_string()));
    for address in endpoint.addr().ip_addrs() {
        assert!(!diagnostic.contains(&address.to_string()));
    }
    assert!(client.route_health().await.unwrap().direct_paths > 0);
    let mut health = client.subscribe_route_health().await.unwrap();
    client.disconnect().await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while health.borrow().connected {
            health.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    client.close().await;
    server.shutdown().await;
    assert!(!endpoint.is_closed());
    assert!(host.sessions(endpoint.id()).await.unwrap().is_empty());
    endpoint.close().await;
}

#[tokio::test]
async fn legacy_alpn_works_in_both_upgrade_directions() {
    let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
    endpoint.set_alpns(vec![ALPN.to_vec()]);
    let key = SecretKey::generate();
    let server = Server::on_shared_endpoint(
        endpoint.clone(),
        std::sync::Arc::new(Host::new(Vec::new()).unwrap()),
        [(key.public(), crate::Access::ALL)].into(),
        None,
    )
    .unwrap();
    let client = Client::connect(Network::direct(key), loopback(&endpoint))
        .await
        .unwrap();
    assert!(client.negotiated_protocol().await.unwrap().legacy);
    assert!(matches!(
        client.call(Request::List).await.unwrap(),
        Response::Sessions(_)
    ));
    client.close().await;
    server.shutdown().await;
    endpoint.close().await;

    let key = SecretKey::generate();
    let server = Server::bind(
        Network::direct(SecretKey::generate()),
        Host::new(Vec::new()).unwrap(),
        [(key.public(), crate::Access::ALL)].into(),
        None,
    )
    .await
    .unwrap();
    let endpoint = Network::direct(key).bind().await.unwrap();
    let connection = endpoint.connect(server.addr(), ALPN).await.unwrap();
    let mut wire = open(&connection).await.unwrap();
    send(&mut wire, &Request::List).await.unwrap();
    assert!(matches!(
        receive::<Response>(&mut wire).await.unwrap(),
        Response::Sessions(_)
    ));
    connection.close(0u32.into(), b"done");
    endpoint.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn cancelled_input_keeps_uncertain_identity_without_replay() {
    let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
    endpoint.set_alpns(vec![ALPN.to_vec()]);
    let address = loopback(&endpoint);
    let (seen, received) = tokio::sync::oneshot::channel();
    let accepting = endpoint.clone();
    let peer = tokio::spawn(async move {
        let connection = accept(accepting.accept().await.unwrap()).await.unwrap();
        let mut wire = accept_stream(&connection).await.unwrap();
        assert!(matches!(
            receive::<Request>(&mut wire).await.unwrap(),
            Request::List
        ));
        send(&mut wire, &Response::Sessions(vec![])).await.unwrap();
        let Request::Input { id, .. } = receive::<Request>(&mut wire).await.unwrap() else {
            panic!("expected input");
        };
        seen.send(id).unwrap();
        connection.closed().await;
    });
    let client = Client::connect(Network::direct(SecretKey::generate()), address)
        .await
        .unwrap();
    let id = crate::Uuid::new_v4();
    let writer = client.clone();
    let call =
        tokio::spawn(async move { writer.call(Request::Input { id, bytes: vec![1] }).await });
    assert_eq!(received.await.unwrap(), id);
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    let diagnostic = client.diagnostics().await;
    assert_eq!(diagnostic["commands"]["input"]["id"], id.to_string());
    assert_eq!(diagnostic["commands"]["input"]["state"], "uncertain");
    assert_ne!(diagnostic["commands"]["writer"], "claimed");
    peer.await.unwrap();
    client.close().await;
    endpoint.close().await;
}

#[tokio::test]
async fn malformed_mutation_reply_never_becomes_claim_evidence() {
    let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
    endpoint.set_alpns(vec![ALPN.to_vec()]);
    let address = loopback(&endpoint);
    let accepting = endpoint.clone();
    let peer = tokio::spawn(async move {
        let connection = accept(accepting.accept().await.unwrap()).await.unwrap();
        let mut wire = accept_stream(&connection).await.unwrap();
        assert!(matches!(
            receive::<Request>(&mut wire).await.unwrap(),
            Request::List
        ));
        send(&mut wire, &Response::Sessions(vec![])).await.unwrap();
        assert!(matches!(
            receive::<Request>(&mut wire).await.unwrap(),
            Request::Claim
        ));
        send(&mut wire, &Response::Sessions(vec![])).await.unwrap();
        connection.closed().await;
    });
    let client = Client::connect(Network::direct(SecretKey::generate()), address)
        .await
        .unwrap();
    assert!(matches!(
        client.call(Request::Claim).await,
        Err(Error::Uncertain(_))
    ));
    assert_ne!(client.diagnostics().await["commands"]["writer"], "claimed");
    peer.await.unwrap();
    client.close().await;
    endpoint.close().await;
}

#[tokio::test]
async fn candidate_lists_reject_cross_peer_and_unbounded_routes_before_binding() {
    let first = EndpointAddr::from(SecretKey::generate().public());
    let second = EndpointAddr::from(SecretKey::generate().public());
    for routes in [vec![], vec![first.clone(), second], vec![first; 9]] {
        assert!(matches!(
            Client::connect_candidates(Network::direct(SecretKey::generate()), routes).await,
            Err(Error::Invalid(_))
        ));
    }
}

#[tokio::test]
async fn engine_io_failure_is_not_retried_and_keeps_the_command_stream() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
        let address = loopback(&endpoint);
        let accepting = endpoint.clone();
        let peer = tokio::spawn(async move {
            let connection = accept(accepting.accept().await.unwrap()).await.unwrap();
            let mut wire = accept_stream(&connection).await.unwrap();
            let Opening::Negotiate { negotiate } = receive::<Opening>(&mut wire).await.unwrap()
            else {
                panic!("expected negotiation");
            };
            let selected = negotiate
                .select(crate::Capabilities::native(false))
                .unwrap();
            assert!(selected.capabilities.supports("engine_errors"));
            send(
                &mut wire,
                &crate::protocol::NegotiationReply::Supported(selected),
            )
            .await
            .unwrap();
            assert!(matches!(
                receive::<Request>(&mut wire).await.unwrap(),
                Request::List
            ));
            send(&mut wire, &Response::Sessions(vec![])).await.unwrap();
            assert!(matches!(
                receive::<Request>(&mut wire).await.unwrap(),
                Request::List
            ));
            send(
                &mut wire,
                &Response::EngineFailure(
                    terminal_engine::Error::new(
                        terminal_engine::ErrorKind::Io(std::io::ErrorKind::NotConnected),
                        "engine transport closed",
                    )
                    .into(),
                ),
            )
            .await
            .unwrap();
            assert!(matches!(
                receive::<Request>(&mut wire).await.unwrap(),
                Request::List
            ));
            send(&mut wire, &Response::Sessions(vec![])).await.unwrap();
            connection.closed().await;
        });
        let client = Client::connect(Network::direct(SecretKey::generate()), address)
            .await
            .unwrap();
        let Err(Error::Engine(error)) = client.call(Request::List).await else {
            panic!("engine I/O failure must remain an application result");
        };
        assert_eq!(
            error.kind(),
            terminal_engine::ErrorKind::Io(std::io::ErrorKind::NotConnected)
        );
        assert!(matches!(
            client.call(Request::List).await.unwrap(),
            Response::Sessions(_)
        ));
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    })
    .await
    .expect("engine errors must not start transport recovery");
}

#[tokio::test]
async fn remote_failures_preserve_delivery_evidence_and_command_streams() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
        let address = loopback(&endpoint);
        let accepting = endpoint.clone();
        let peer = tokio::spawn(async move {
            let connection = accept(accepting.accept().await.unwrap()).await.unwrap();
            let mut wire = accept_stream(&connection).await.unwrap();
            let Opening::Negotiate { negotiate } = receive(&mut wire).await.unwrap() else {
                panic!("expected negotiation");
            };
            let selected = negotiate
                .select(crate::Capabilities::native(false))
                .unwrap();
            assert!(selected.capabilities.supports("remote_errors"));
            send(
                &mut wire,
                &crate::protocol::NegotiationReply::Supported(selected),
            )
            .await
            .unwrap();
            assert!(matches!(
                receive::<Request>(&mut wire).await.unwrap(),
                Request::List
            ));
            send(&mut wire, &Response::Sessions(vec![])).await.unwrap();
            for error in [
                Error::Denied,
                Error::Busy,
                Error::Invalid("access denied".into()),
                Error::Uncertain("query the receipt".into()),
            ] {
                assert!(matches!(
                    receive::<Request>(&mut wire).await.unwrap(),
                    Request::Input { .. }
                ));
                crate::server::reply(&mut wire, Err(error), true, true, Duration::from_secs(30))
                    .await
                    .unwrap();
            }
            let mut watch = accept_stream(&connection).await.unwrap();
            assert!(matches!(
                receive::<Request>(&mut watch).await.unwrap(),
                Request::Watch { .. }
            ));
            crate::server::reply(
                &mut watch,
                Err(Error::Denied),
                true,
                true,
                Duration::from_secs(30),
            )
            .await
            .unwrap();
            assert!(matches!(
                receive::<Request>(&mut wire).await.unwrap(),
                Request::List
            ));
            crate::server::reply(
                &mut wire,
                Err(terminal_engine::persistence::Error {
                    kind: terminal_engine::persistence::ErrorKind::Integrity,
                    message: "disconnected: misleading diagnostics".into(),
                }
                .into()),
                true,
                true,
                Duration::from_secs(30),
            )
            .await
            .unwrap();
            assert!(matches!(
                receive::<Request>(&mut wire).await.unwrap(),
                Request::List
            ));
            send(&mut wire, &Response::Sessions(vec![])).await.unwrap();
            connection.closed().await;
        });
        let client = Client::connect(Network::direct(SecretKey::generate()), address)
            .await
            .unwrap();
        for index in 0..4 {
            let error = client
                .call(Request::Input {
                    id: crate::Uuid::new_v4(),
                    bytes: vec![b'x'],
                })
                .await
                .unwrap_err();
            match (index, error) {
                (0, Error::Denied)
                | (1, Error::Busy)
                | (2, Error::Invalid(_))
                | (3, Error::Uncertain(_)) => {}
                (_, error) => panic!("lost remote failure category: {error:?}"),
            }
            assert_eq!(
                client.diagnostics().await["commands"]["input"]["state"],
                if index == 3 { "uncertain" } else { "rejected" },
            );
        }
        assert!(matches!(
            client
                .call(Request::Watch {
                    since: crate::Cursor {
                        session: serde_json::from_value(serde_json::json!(crate::Uuid::new_v4()))
                            .unwrap(),
                        sequence: 0,
                    },
                })
                .await,
            Err(Error::Denied)
        ));
        assert!(matches!(
            client.call(Request::List).await,
            Err(Error::Persistence(error))
                if error.kind == terminal_engine::persistence::ErrorKind::Integrity
        ));
        assert!(matches!(
            client.call(Request::List).await.unwrap(),
            Response::Sessions(_)
        ));
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    })
    .await
    .expect("remote application errors must not start recovery or replay input");
}
