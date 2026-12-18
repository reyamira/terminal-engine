use super::*;
use crate::{Client, Host, Request, Response, Server};
use serde_json::{Value, json};
use std::net::{Ipv4Addr, SocketAddr};

#[path = "../../tests/fixtures/v0_8_0/mod.rs"]
mod released;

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
fn released_command_and_response_envelopes_remain_readable_in_both_directions() {
    let session = "00000000-0000-0000-0000-000000000001";
    let requests = [
        json!("list"),
        json!("claim"),
        json!("release"),
        json!("checkpoint"),
        json!({"attach":{"session":session}}),
        json!({"sync":{"since":null}}),
        json!({"view":{"since":null}}),
        json!({"watch":{"since":{"session":session,"sequence":7}}}),
        json!({"view_watch":{"since":{"session":session,"sequence":7}}}),
        json!({"input":{"id":session,"bytes":"AP8="}}),
        json!({"receipt":{"id":session}}),
        json!({"resize":{"columns":80,"rows":24}}),
        json!({"history":{"after":null,"limit":8}}),
        json!({"download":{"name":"output","offset":0}}),
        json!({"upload":{"name":"input","offset":0,"bytes":"AP8=","finish":true}}),
        json!("semantic"),
        json!({"semantic_watch":{"since":null}}),
        json!("collaboration"),
        json!({"collaboration_watch":{"since":null}}),
        json!({"attach_controlled":{"session":session,"write":false,"expires":null}}),
        json!("detach_idle"),
    ];
    for value in requests {
        let old: released::protocol::Request = serde_json::from_value(value.clone()).unwrap();
        let current: Request = serde_json::from_slice(&serde_json::to_vec(&old).unwrap()).unwrap();
        let old_again: released::protocol::Request =
            serde_json::from_slice(&serde_json::to_vec(&current).unwrap()).unwrap();
        assert_eq!(serde_json::to_value(old_again).unwrap(), value);
    }
    for value in [
        json!("ok"),
        json!({"sessions":[]}),
        json!({"attached":session}),
        json!({"checkpoint":"AP8="}),
        json!({"chunk":{"offset":0,"bytes":"AP8=","eof":true}}),
        json!({"uploaded":{"offset":2}}),
        json!({"input":"unknown"}),
        json!({"failure":"not permitted"}),
        json!({"uncertain":"receipt required"}),
    ] {
        let old: released::protocol::Response = serde_json::from_value(value.clone()).unwrap();
        let current: Response = serde_json::from_slice(&serde_json::to_vec(&old).unwrap()).unwrap();
        let old_again: released::protocol::Response =
            serde_json::from_slice(&serde_json::to_vec(&current).unwrap()).unwrap();
        assert_eq!(serde_json::to_value(old_again).unwrap(), value);
    }
    let extended = serde_json::to_value(Response::EngineFailure(
        terminal_engine::Error::new(terminal_engine::ErrorKind::Unsupported, "unsupported").into(),
    ))
    .unwrap();
    assert!(serde_json::from_value::<released::protocol::Response>(extended).is_err());
}

#[test]
fn release_negotiation_tolerates_extensions_but_never_enables_unoffered_errors() {
    let old_offer = serde_json::to_vec(&released::protocol::Negotiation::current()).unwrap();
    let offer: crate::protocol::Negotiation = serde_json::from_slice(&old_offer).unwrap();
    let selected = offer.select(crate::Capabilities::native(false)).unwrap();
    assert!(!selected.capabilities.supports("engine_errors"));
    assert!(!selected.capabilities.supports("remote_errors"));
    let old_selected: released::protocol::NegotiationReply = serde_json::from_slice(
        &serde_json::to_vec(&crate::protocol::NegotiationReply::Supported(selected)).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        old_selected,
        released::protocol::NegotiationReply::Supported(_)
    ));

    let new_offer = serde_json::to_vec(&crate::protocol::Negotiation::current()).unwrap();
    let offer: released::protocol::Negotiation = serde_json::from_slice(&new_offer).unwrap();
    let selected = offer
        .select(released::protocol::Capabilities::native(false))
        .unwrap();
    let selected: crate::NegotiatedProtocol =
        serde_json::from_slice(&serde_json::to_vec(&selected).unwrap()).unwrap();
    assert!(!selected.capabilities.supports("engine_errors"));
    assert!(!selected.capabilities.supports("remote_errors"));

    let extended = json!({"version":2,"legacy":false,"future_metadata":true,
        "capabilities":{"operations":["future_extension"],"future_metadata":true}});
    let current: crate::NegotiatedProtocol = serde_json::from_value(extended.clone()).unwrap();
    let old: released::protocol::NegotiatedProtocol = serde_json::from_value(extended).unwrap();
    assert!(current.capabilities.supports("future_extension"));
    assert!(old.capabilities.supports("future_extension"));
    assert!(current.preflight(&Request::Semantic).is_err());
    let extended_offer = json!({"minimum":2,"maximum":3,"future_metadata":true});
    let offer: crate::protocol::Negotiation = serde_json::from_value(extended_offer).unwrap();
    assert!(
        !offer
            .select(crate::Capabilities::native(false))
            .unwrap()
            .capabilities
            .supports("engine_errors")
    );
}

#[test]
fn unknown_mutations_and_ambiguous_openings_fail_closed() {
    for value in [
        json!({"resize":{"columns":80,"rows":24,"future_side_effect":true}}),
        json!({"future_command":{}}),
    ] {
        assert!(serde_json::from_value::<Request>(value.clone()).is_err());
        assert!(serde_json::from_value::<released::protocol::Request>(value).is_err());
    }
    for value in [
        json!({"negotiate":{"minimum":2,"maximum":2},"predecessor":vec![0;32]}),
        json!({"negotiate":{"minimum":2,"maximum":2},"future_side_effect":true}),
        json!({"predecessor":vec![0;32],"future_side_effect":true}),
    ] {
        assert!(serde_json::from_value::<Opening>(value).is_err());
    }
    for value in [json!({"future_response":{}}), json!({"FutureReply":{}})] {
        assert!(serde_json::from_value::<Response>(value.clone()).is_err());
        assert!(serde_json::from_value::<released::protocol::Response>(value).is_err());
    }
    let response = json!({"uploaded":{"offset":2,"future_metadata":true}});
    let current: Response = serde_json::from_value(response.clone()).unwrap();
    let old: released::protocol::Response = serde_json::from_value(response).unwrap();
    assert!(matches!(current, Response::Uploaded { offset: 2 }));
    assert!(matches!(
        old,
        released::protocol::Response::Uploaded { offset: 2 }
    ));
    for (minimum, maximum) in [(0, 1), (3, 4), (3, 2), (u16::MAX, u16::MAX)] {
        let offer = json!({"minimum":minimum,"maximum":maximum});
        assert!(
            serde_json::from_value::<crate::protocol::Negotiation>(offer.clone())
                .unwrap()
                .select(crate::Capabilities::native(false))
                .is_err()
        );
        assert!(
            serde_json::from_value::<released::protocol::Negotiation>(offer)
                .unwrap()
                .select(released::protocol::Capabilities::native(false))
                .is_err()
        );
    }
    for (minimum, maximum) in [(2, 2), (0, u16::MAX)] {
        let offer: crate::protocol::Negotiation =
            serde_json::from_value(json!({"minimum":minimum,"maximum":maximum})).unwrap();
        assert_eq!(
            offer
                .select(crate::Capabilities::native(false))
                .unwrap()
                .version,
            2
        );
    }
}

#[tokio::test]
async fn current_client_uses_released_framing_and_denies_features_without_sending_them() {
    tokio::time::timeout(Duration::from_secs(3), async {
        for negotiated in [true, false] {
            let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
            endpoint.set_alpns(vec![
                if negotiated {
                    released::NEGOTIATION_ALPN
                } else {
                    released::ALPN
                }
                .to_vec(),
            ]);
            let address = loopback(&endpoint);
            let accepting = endpoint.clone();
            let peer = tokio::spawn(async move {
                let connection = accepting.accept().await.unwrap().await.unwrap();
                let (mut send, mut receive) = connection.accept_bi().await.unwrap();
                if negotiated {
                    let released::Opening::Negotiate { negotiate } =
                        released::receive(&mut receive).await.unwrap()
                    else {
                        panic!("expected released negotiation");
                    };
                    let selected = negotiate
                        .select(released::protocol::Capabilities::native(false))
                        .unwrap();
                    released::send(
                        &mut send,
                        &released::protocol::NegotiationReply::Supported(selected),
                    )
                    .await;
                }
                for _ in 0..2 {
                    assert!(matches!(
                        released::receive::<released::protocol::Request>(&mut receive)
                            .await
                            .unwrap(),
                        released::protocol::Request::List
                    ));
                    released::send(&mut send, &released::protocol::Response::Sessions(vec![]))
                        .await;
                }
                connection.closed().await;
            });
            let client = Client::connect(Network::direct(SecretKey::generate()), address)
                .await
                .unwrap();
            let protocol = client.negotiated_protocol().await.unwrap();
            assert_eq!(protocol.legacy, !negotiated);
            assert!(!protocol.capabilities.supports("engine_errors"));
            let denied = if negotiated {
                Request::Upload {
                    name: "input".into(),
                    offset: 0,
                    bytes: vec![0, 255],
                    finish: true,
                }
            } else {
                Request::Semantic
            };
            assert!(matches!(
                client.call(denied).await,
                Err(Error::Engine(error)) if error.kind() == terminal_engine::ErrorKind::Unsupported
            ));
            assert!(matches!(
                client.call(Request::List).await.unwrap(),
                Response::Sessions(_)
            ));
            client.close().await;
            peer.await.unwrap();
            endpoint.close().await;
        }
    })
    .await
    .expect("released wire exchange must complete promptly");
}

#[tokio::test]
async fn released_readers_accept_current_server_on_both_alpns() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let key = SecretKey::generate();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            Host::new(vec![]).unwrap(),
            [(key.public(), crate::Access::ALL)].into(),
            None,
        )
        .await
        .unwrap();
        let endpoint = Network::direct(key).bind().await.unwrap();
        for alpn in [released::NEGOTIATION_ALPN, released::ALPN] {
            let connection = endpoint.connect(server.addr(), alpn).await.unwrap();
            let (mut send, mut receive) = connection.open_bi().await.unwrap();
            if alpn == released::NEGOTIATION_ALPN {
                released::send(
                    &mut send,
                    &released::Opening::Negotiate {
                        negotiate: released::protocol::Negotiation::current(),
                    },
                )
                .await;
                let released::protocol::NegotiationReply::Supported(protocol) =
                    released::receive(&mut receive).await.unwrap()
                else {
                    panic!("release rejected");
                };
                assert_eq!(protocol.version, released::protocol::PROTOCOL_VERSION);
                assert!(!protocol.capabilities.supports("engine_errors"));
            }
            released::send(&mut send, &released::protocol::Request::List).await;
            assert!(matches!(
                released::receive::<released::protocol::Response>(&mut receive)
                    .await
                    .unwrap(),
                released::protocol::Response::Sessions(_)
            ));
            released::send(
                &mut send,
                &released::protocol::Request::Attach {
                    session: serde_json::from_value(json!("00000000-0000-0000-0000-000000000001"))
                        .unwrap(),
                },
            )
            .await;
            assert!(matches!(
                released::receive::<released::protocol::Response>(&mut receive)
                    .await
                    .unwrap(),
                released::protocol::Response::Failure(_)
            ));
            released::send(&mut send, &released::protocol::Request::List).await;
            assert!(matches!(
                released::receive::<released::protocol::Response>(&mut receive)
                    .await
                    .unwrap(),
                released::protocol::Response::Sessions(_)
            ));
            connection.close(0u32.into(), b"done");
        }
        for (minimum, maximum) in [(3, 3), (3, 2)] {
            let connection = endpoint.connect(server.addr(), released::NEGOTIATION_ALPN).await.unwrap();
            let (mut send, mut receive) = connection.open_bi().await.unwrap();
            released::send(&mut send, &released::Opening::Negotiate {
                negotiate: released::protocol::Negotiation { minimum, maximum },
            }).await;
            // QUIC close can discard a queued reply. The authenticated close code
            // is authoritative, whether or not the optional reply arrived first.
            assert!(matches!(
                released::receive::<released::protocol::NegotiationReply>(&mut receive).await,
                Ok(released::protocol::NegotiationReply::Unsupported) | Err(Error::Disconnected(_))
            ));
            assert!(matches!(
                connection.closed().await,
                iroh::endpoint::ConnectionError::ApplicationClosed(close) if close.error_code == INVALID_CLOSE.into()
            ));
        }
        endpoint.close().await;
        server.shutdown().await;
    })
    .await
    .expect("released readers must complete promptly");
}

#[tokio::test]
async fn incompatible_replies_stop_before_initialization_without_retry() {
    tokio::time::timeout(Duration::from_secs(3), async {
        for reply in [
            json!({"Supported":{"version":3,"legacy":false,"capabilities":{"operations":[]}}}),
            json!({"Supported":{"version":2,"legacy":true,"capabilities":{"operations":[]}}}),
            json!("Unsupported"),
            json!({"FutureReply":{}}),
        ] {
            let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
            let address = loopback(&endpoint);
            let accepting = endpoint.clone();
            let peer = tokio::spawn(async move {
                let connection = accepting.accept().await.unwrap().await.unwrap();
                let (mut send, mut receive) = connection.accept_bi().await.unwrap();
                assert!(matches!(
                    released::receive::<released::Opening>(&mut receive)
                        .await
                        .unwrap(),
                    released::Opening::Negotiate { .. }
                ));
                released::send(&mut send, &reply).await;
                assert!(released::receive::<Value>(&mut receive).await.is_err());
            });
            // Keep the transport alive so its authenticated close reaches the peer.
            let client_endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
            assert!(matches!(
                Client::connect_on(client_endpoint.clone(), address).await,
                Err(Error::Invalid(_))
            ));
            peer.await.unwrap();
            client_endpoint.close().await;
            endpoint.close().await;
        }
    })
    .await
    .expect("incompatible negotiation must not enter transport retries");
}

#[tokio::test]
async fn released_response_reader_receives_typed_errors_as_legacy_results() {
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
            let engine_errors = selected.capabilities.supports("engine_errors");
            assert!(!engine_errors);
            send(
                &mut wire,
                &crate::protocol::NegotiationReply::Supported(selected),
            )
            .await
            .unwrap();
            for wrapped in [false, true] {
                for error in [
                    Error::Denied,
                    Error::Busy,
                    Error::Invalid("bad request".into()),
                    terminal_engine::persistence::Error {
                        kind: terminal_engine::persistence::ErrorKind::Integrity,
                        message: "checkpoint failed".into(),
                    }
                    .into(),
                    terminal_engine::Error::new(
                        terminal_engine::ErrorKind::Unsupported,
                        "engine operation unsupported",
                    )
                    .into(),
                    Error::Uncertain("query the receipt".into()),
                ] {
                    assert!(matches!(
                        receive::<Request>(&mut wire).await.unwrap(),
                        Request::List
                    ));
                    let result = if wrapped {
                        Ok(match error {
                            Error::Engine(error) => Response::EngineFailure(error.into()),
                            error => Response::RemoteFailure(error.into()),
                        })
                    } else {
                        Err(error)
                    };
                    crate::server::reply(
                        &mut wire,
                        result,
                        engine_errors,
                        false,
                        Duration::from_secs(30),
                    )
                    .await
                    .unwrap();
                }
            }
            connection.closed().await;
        });
        let client = Network::direct(SecretKey::generate()).bind().await.unwrap();
        let connection = client
            .connect(address, released::NEGOTIATION_ALPN)
            .await
            .unwrap();
        let (mut send, mut receive) = connection.open_bi().await.unwrap();
        released::send(
            &mut send,
            &released::Opening::Negotiate {
                negotiate: released::protocol::Negotiation::current(),
            },
        )
        .await;
        let _: released::protocol::NegotiationReply =
            released::receive(&mut receive).await.unwrap();
        for _ in 0..2 {
            for _ in 0..5 {
                released::send(&mut send, &released::protocol::Request::List).await;
                assert!(matches!(
                    released::receive(&mut receive).await.unwrap(),
                    released::protocol::Response::Failure(_)
                ));
            }
            released::send(&mut send, &released::protocol::Request::List).await;
            assert!(matches!(
                released::receive(&mut receive).await.unwrap(),
                released::protocol::Response::Uncertain(message) if message == "query the receipt"
            ));
        }
        connection.close(0u32.into(), b"done");
        peer.await.unwrap();
        client.close().await;
        endpoint.close().await;
    })
    .await
    .expect("legacy error replies must complete promptly");
}
