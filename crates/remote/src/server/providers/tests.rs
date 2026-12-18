use super::*;
use std::time::Duration;

async fn loopback(alpn: &[u8]) -> iroh::Endpoint {
    iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .clear_relay_transports()
        .clear_address_lookup()
        .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
        .net_report_config(iroh::endpoint::NetReportConfig::minimal())
        .alpns(vec![alpn.to_vec()])
        .bind()
        .await
        .unwrap()
}

fn typed_requests() -> [Request; 3] {
    [
        Request::Paste {
            id: Uuid::new_v4(),
            bytes: b"approved".to_vec(),
            approved: true,
            bracketed: false,
        },
        Request::Mouse {
            id: Uuid::new_v4(),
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
            id: Uuid::new_v4(),
            focused: true,
        },
    ]
}

#[tokio::test]
async fn publisher_typed_input_preflight_preserves_legacy_attachment() {
    timeout(Duration::from_secs(3), async {
        for (alpn, supports_input) in [
            (b"terminal-engine/control/2/errors/3".as_slice(), false),
            (b"terminal-engine/control/2/input/1".as_slice(), true),
        ] {
            let daemon = loopback(alpn).await;
            let publisher = loopback(alpn).await;
            let (outgoing, incoming) =
                tokio::join!(publisher.connect(daemon.addr(), alpn), async {
                    daemon.accept().await.unwrap().await.unwrap()
                },);
            let publisher_conn = outgoing.unwrap();
            let session: SessionId =
                serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap();
            let provider = Arc::new(Provider {
                conn: incoming,
                grant: device::Grant {
                    access: Access::ALL,
                    session: Some(session),
                    expires: None,
                },
                sessions: vec![session],
                end: CancellationToken::new(),
            });
            let requests = typed_requests();
            let forward = async {
                let link = Link::attach(
                    provider,
                    daemon.id(),
                    Access::ALL,
                    Request::Attach { session },
                    ServerConfig::default(),
                )
                .await
                .unwrap();
                for request in requests {
                    let result = link.call(request).await;
                    if supports_input {
                        assert!(matches!(result, Ok(Response::Ok)), "{result:?}");
                    } else {
                        assert!(matches!(result, Err(Error::Invalid(_))), "{result:?}");
                    }
                    // Rejected input must not take or damage the ordered stream.
                    assert!(matches!(
                        link.call(Request::Input {
                            id: Uuid::new_v4(),
                            bytes: b"still attached".to_vec(),
                        })
                        .await,
                        Ok(Response::Ok)
                    ));
                }
                link.finish().await;
            };
            let serve = async {
                let mut wire = network::accept_stream(&publisher_conn).await.unwrap();
                assert!(matches!(
                    network::receive::<Open>(&mut wire).await.unwrap(),
                    Open::Attach { session: attached, .. } if attached == session
                ));
                network::send(&mut wire, &Some(Uuid::new_v4()))
                    .await
                    .unwrap();
                for _ in 0..3 {
                    if supports_input {
                        assert!(matches!(
                            network::receive::<Option<Request>>(&mut wire)
                                .await
                                .unwrap(),
                            Some(
                                Request::Paste { .. }
                                    | Request::Mouse { .. }
                                    | Request::Focus { .. }
                            )
                        ));
                        network::send(&mut wire, &Response::Ok).await.unwrap();
                    }
                    assert!(matches!(
                        network::receive::<Option<Request>>(&mut wire).await.unwrap(),
                        Some(Request::Input { bytes, .. }) if bytes == b"still attached"
                    ));
                    network::send(&mut wire, &Response::Ok).await.unwrap();
                }
                assert!(
                    network::receive::<Option<Request>>(&mut wire)
                        .await
                        .unwrap()
                        .is_none()
                );
                network::send(&mut wire, &()).await.unwrap();
            };
            tokio::join!(forward, serve);
            publisher.close().await;
            daemon.close().await;
        }
    })
    .await
    .expect("publisher typed input preflight deadline");
}
