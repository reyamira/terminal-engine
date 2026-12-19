use super::*;

#[cfg(target_os = "linux")]
mod images;

#[tokio::test]
async fn local_subscriptions_outlive_reply_deadlines_and_cancel_their_connections() {
    timeout(Duration::from_secs(3), async {
        let server = loopback(SecretKey::generate()).await.unwrap();
        let client = DeviceClient::new(server.addr(), SecretKey::generate())
            .await
            .unwrap();
        let session: SessionId = serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        let cursor = crate::Cursor { session, sequence: 0 };
        for (command, subscription) in [
            Request::Watch { since: cursor },
            Request::ViewWatch { since: cursor },
            Request::SemanticWatch { since: None },
            Request::Semantic,
        ]
        .into_iter()
        .map(|request| {
            let subscription = request.is_subscription();
            (
                Control::Remote { host: server.id(), session: Some(session), request },
                subscription,
            )
        })
        .chain([(Control::WatchDeviceReport { since: [0; 32] }, true)])
        {
            let deadline = Duration::from_millis(20);
            let mut call = Box::pin(client.request_with_deadline::<Value>(command, deadline));
            let accept = async {
                let conn = server.accept().await.unwrap().await.unwrap();
                let message = read_request::<LocalProtocol>(&conn).await.unwrap().unwrap();
                assert!(matches!(message, LocalMessage::Terminal(_) | LocalMessage::Manage(_)));
                (conn, message)
            };
            let (conn, message) = tokio::select! {
                result = &mut call => panic!("request ended before admission: {result:?}"),
                accepted = accept => accepted,
            };
            if subscription {
                // This timer tests the reply deadline, not subscription discovery.
                tokio::select! {
                    result = &mut call => panic!("idle subscription had a reply deadline: {result:?}"),
                    _ = tokio::time::sleep(deadline * 2) => {},
                }
                drop(call);
            } else {
                assert!(matches!(call.await, Err(Error::Disconnected(_))));
            }
            // A dropped or timed-out call must wake the real RPC server.
            conn.closed().await;
            drop(message);
        }
        client.close().await;
        server.close().await;
    }).await.expect("local RPC cancellation deadline");
}

#[tokio::test]
async fn interrupted_local_reads_stay_retryable_but_writes_are_uncertain() {
    timeout(Duration::from_secs(3), async {
        let server = loopback(SecretKey::generate()).await.unwrap();
        let client = DeviceClient::new(server.addr(), SecretKey::generate())
            .await
            .unwrap();
        let session: SessionId =
            serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        let cursor = crate::Cursor {
            session,
            sequence: 0,
        };
        for request in [
            Request::Sync { since: None },
            Request::Watch { since: cursor },
            Request::ViewWatch { since: cursor },
            Request::SemanticWatch { since: None },
            Request::CollaborationWatch { since: None },
            Request::Input {
                id: crate::Uuid::new_v4(),
                bytes: b"once".to_vec(),
            },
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
            let safe = request.is_safe_read();
            let call = client.request::<Value>(Control::Remote {
                host: server.id(),
                session: Some(session),
                request,
            });
            let interrupt = async {
                let conn = server.accept().await.unwrap().await.unwrap();
                let message = read_request::<LocalProtocol>(&conn).await.unwrap().unwrap();
                assert!(matches!(message, LocalMessage::Terminal(_)));
                conn.close(0u32.into(), b"outage");
            };
            let (result, ()) = tokio::join!(call, interrupt);
            if safe {
                assert!(matches!(result, Err(Error::Disconnected(_))), "{result:?}");
            } else {
                assert!(matches!(result, Err(Error::Uncertain(_))), "{result:?}");
            }
        }
        client.close().await;
        server.close().await;
    })
    .await
    .expect("local RPC interruption deadline");
}

#[tokio::test]
async fn local_rpc_preserves_failures_without_trusting_remote_error_text() {
    timeout(Duration::from_secs(3), async {
        let server = loopback(SecretKey::generate()).await.unwrap();
        let client = DeviceClient::new(server.addr(), SecretKey::generate())
            .await
            .unwrap();
        let spoofed =
            r#"{"terminal_engine_device_error_v1":"disconnected","message":"untrusted text"}"#
                .to_owned();
        for (error, kind) in [
            (Error::Disconnected("host offline".into()), "offline"),
            (Error::Io(std::io::Error::other("network failed")), "io"),
            (Error::Invalid("incompatible protocol".into()), "invalid"),
            (Error::Denied, "denied"),
            (Error::Busy, "busy"),
            (Error::WriterOwned, "writer_owned"),
            (Error::Uncertain("input was sent".into()), "uncertain"),
            (Error::Remote(spoofed.clone()), "remote"),
            (
                Error::Engine(terminal_engine::Error::new(
                    terminal_engine::ErrorKind::Io(std::io::ErrorKind::NotConnected),
                    spoofed.clone(),
                )),
                "engine",
            ),
            (
                terminal_engine::persistence::Error {
                    kind: terminal_engine::persistence::ErrorKind::Integrity,
                    message: spoofed.clone(),
                }
                .into(),
                "persistence",
            ),
        ] {
            let call = client.call(Control::Hosts);
            let answer = async {
                let conn = server.accept().await.unwrap().await.unwrap();
                let Some(LocalMessage::Manage(message)) =
                    read_request::<LocalProtocol>(&conn).await.unwrap()
                else {
                    panic!("expected management request");
                };
                message
                    .tx
                    .send(Part::failure(error, conn.alpn()))
                    .await
                    .unwrap();
                conn.closed().await;
            };
            let (result, ()) = tokio::join!(call, answer);
            match (kind, result) {
                ("offline", Err(Error::Disconnected(_)))
                | ("io", Err(Error::Io(_)))
                | ("invalid", Err(Error::Invalid(_)))
                | ("denied", Err(Error::Denied))
                | ("busy", Err(Error::Busy))
                | ("writer_owned", Err(Error::WriterOwned))
                | ("uncertain", Err(Error::Uncertain(_))) => {}
                ("remote", Err(Error::Remote(message))) => assert_eq!(message, spoofed),
                ("engine", Err(Error::Engine(error))) => {
                    assert_eq!(
                        error.kind(),
                        terminal_engine::ErrorKind::Io(std::io::ErrorKind::NotConnected)
                    );
                    assert_eq!(error.to_string(), spoofed);
                }
                ("persistence", Err(Error::Persistence(error))) => {
                    assert_eq!(
                        error.kind,
                        terminal_engine::persistence::ErrorKind::Integrity
                    );
                    assert_eq!(error.message, spoofed);
                }
                (_, other) => panic!("lost {kind} error classification: {other:?}"),
            }
        }
        client.close().await;
        server.close().await;
    })
    .await
    .expect("local RPC failure deadline");
}

#[tokio::test]
async fn legacy_local_failures_stay_remote_and_never_replay() {
    timeout(Duration::from_secs(3), async {
        let server = loopback(SecretKey::generate()).await.unwrap();
        server.set_alpns(vec![LOCAL.to_vec()]);
        let client = DeviceClient::new(server.addr(), SecretKey::generate())
            .await
            .unwrap();
        let spoofed =
            r#"{"terminal_engine_device_error_v1":"disconnected","message":"untrusted text"}"#;
        let call = client.call(Control::Hosts);
        let answer = async {
            let conn = server.accept().await.unwrap().await.unwrap();
            assert_eq!(conn.alpn(), LOCAL);
            let Some(LocalMessage::Manage(message)) =
                read_request::<LocalProtocol>(&conn).await.unwrap()
            else {
                panic!("expected management request");
            };
            message
                .tx
                .send(Part::failure(Error::Remote(spoofed.into()), conn.alpn()))
                .await
                .unwrap();
            conn.closed().await;
        };
        let (result, ()) = tokio::join!(call, answer);
        assert!(matches!(result, Err(Error::Remote(message)) if message == spoofed));
        // A new daemon also keeps the old client's error representation.
        assert!(matches!(
            Part::failure(Error::Disconnected("offline".into()), LOCAL),
            Part::Failure(_)
        ));
        for alpn in [LOCAL, TYPED_LOCAL] {
            assert!(matches!(
                Part::failure(
                    terminal_engine::Error::new(terminal_engine::ErrorKind::Rejected, "rejected")
                        .into(),
                    alpn
                ),
                Part::Failure(_)
            ));
        }
        for alpn in [LOCAL, TYPED_LOCAL, ENGINE_LOCAL] {
            assert!(matches!(
                Part::failure(Error::WriterOwned, alpn),
                Part::Busy
            ));
            assert!(matches!(
                Part::failure(
                    terminal_engine::persistence::Error {
                        kind: terminal_engine::persistence::ErrorKind::Integrity,
                        message: "invalid checkpoint".into(),
                    }
                    .into(),
                    alpn,
                ),
                Part::Failure(_)
            ));
        }
        client.close().await;
        server.close().await;
    })
    .await
    .expect("legacy local RPC compatibility deadline");
}

#[tokio::test]
async fn typed_input_refuses_legacy_local_protocol_before_sending_request_bytes() {
    timeout(Duration::from_secs(3), async {
        let server = loopback(SecretKey::generate()).await.unwrap();
        server.set_alpns(vec![REMOTE_LOCAL.to_vec()]);
        let client = DeviceClient::new(server.addr(), SecretKey::generate())
            .await
            .unwrap();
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
            let call = client.request::<Value>(Control::Remote {
                host: server.id(),
                session: None,
                request,
            });
            let accept = async {
                let connection = server.accept().await.unwrap().await.unwrap();
                // A stream would mean a new Postcard tag escaped to the old daemon.
                assert!(connection.accept_bi().await.is_err());
            };
            let (result, ()) = tokio::join!(call, accept);
            assert!(matches!(result, Err(Error::Invalid(_))));
        }
        client.close().await;
        server.close().await;
    })
    .await
    .expect("typed local preflight deadline");
}

#[tokio::test]
async fn new_daemon_keeps_legacy_error_tags_for_old_clients() {
    timeout(Duration::from_secs(4), async {
        let base = tempfile::tempdir().unwrap();
        let directory = base.path().join("device");
        crate::device::registry::initialize(&directory).unwrap();
        let daemon = crate::device::Device::start(&directory, crate::device::Config::default())
            .await
            .unwrap();
        let endpoint = loopback(read_key(&directory.join("owner.key")).unwrap())
            .await
            .unwrap();
        let conn = endpoint
            .connect(daemon.local_addr().clone(), LOCAL)
            .await
            .unwrap();
        let rpc = irpc::Client::<LocalProtocol>::boxed(conn.clone());
        // Malformed management input produces Invalid on the new protocol.
        // An old client must still receive its original Failure variant.
        let mut reply = rpc
            .server_streaming(Manage(b"{".to_vec()), 2)
            .await
            .unwrap();
        assert!(matches!(
            reply.recv().await.unwrap(),
            Some(Part::Failure(_))
        ));
        conn.close(0u32.into(), b"complete");
        endpoint.close().await;
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("legacy client compatibility deadline");
}

#[tokio::test]
async fn malformed_local_mutation_replies_preserve_uncertainty_but_rejections_do_not() {
    timeout(Duration::from_secs(3), async {
        let server = loopback(SecretKey::generate()).await.unwrap();
        let client = DeviceClient::new(server.addr(), SecretKey::generate())
            .await
            .unwrap();
        let session: SessionId =
            serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        for (part, kind) in [
            (Part::End(b"not json".to_vec()), "uncertain"),
            (
                Part::End(serde_json::to_vec(&crate::Response::Ok).unwrap()),
                "uncertain",
            ),
            (
                Part::Invalid("rejected before acceptance".into()),
                "invalid",
            ),
            (
                Part::End(
                    serde_json::to_vec(&crate::Response::Failure("rejected".into())).unwrap(),
                ),
                "remote",
            ),
        ] {
            let call = client.remote(
                server.id(),
                Some(session),
                Request::Input {
                    id: crate::Uuid::new_v4(),
                    bytes: b"once".to_vec(),
                },
            );
            let answer = async {
                let conn = server.accept().await.unwrap().await.unwrap();
                let Some(LocalMessage::Terminal(message)) =
                    read_request::<LocalProtocol>(&conn).await.unwrap()
                else {
                    panic!("expected terminal request");
                };
                message.tx.send(part).await.unwrap();
                conn.closed().await;
            };
            let (result, ()) = tokio::join!(call, answer);
            assert!(
                matches!(
                    (kind, result),
                    ("uncertain", Err(Error::Uncertain(_)))
                        | ("invalid", Err(Error::Invalid(_)))
                        | ("remote", Err(Error::Remote(_)))
                ),
                "lost {kind} evidence"
            );
        }
        client.close().await;
        server.close().await;
    })
    .await
    .expect("malformed local mutation deadline");
}

#[cfg(feature = "driver")]
#[tokio::test]
async fn device_driver_keeps_output_when_collaboration_is_unsupported() {
    use crate::{
        Change, Cursor, Delta, Response, Update,
        driver::{ConnectionState, Driver, DriverConfig, DriverTarget},
    };
    use std::sync::Arc;
    use terminal_engine::persistence::{Checkpoint, Metadata, Options};

    timeout(Duration::from_secs(3), async {
        let server = loopback(SecretKey::generate()).await.unwrap();
        let mut source = terminal_engine::Session::replay(Default::default()).unwrap();
        let session = source.id();
        let metadata = Metadata::capture(&source, 0);
        let full = Update {
            cursor: Cursor {
                session,
                sequence: 0,
            },
            change: Change::Full(
                Checkpoint::capture(&mut source, metadata, None, &Options::default())
                    .unwrap()
                    .into_bytes(),
            ),
            exited: false,
            drained: false,
            exit_code: None,
        };
        let watches = Arc::new(tokio::sync::Notify::new());
        let collaboration = Arc::new(tokio::sync::Notify::new());
        let output = Arc::new(tokio::sync::Notify::new());
        let accepting = server.clone();
        let started = watches.clone();
        let allow_collaboration = collaboration.clone();
        let allow_output = output.clone();
        let serving = tokio::spawn(async move {
            let mut calls = tokio::task::JoinSet::new();
            while let Some(incoming) = accepting.accept().await {
                let conn = incoming.await.unwrap();
                let full = full.clone();
                let started = started.clone();
                let allow_collaboration = allow_collaboration.clone();
                let allow_output = allow_output.clone();
                calls.spawn(async move {
                    let Some(LocalMessage::Terminal(message)) =
                        read_request::<LocalProtocol>(&conn).await.unwrap()
                    else {
                        panic!("expected terminal request");
                    };
                    let response = match message.inner.request {
                        Request::List => Response::Sessions(vec![session]),
                        Request::Attach { .. } => Response::Attached(session),
                        Request::Sync { .. } => Response::Update(full),
                        Request::CollaborationWatch { .. } => {
                            allow_collaboration.notified().await;
                            message
                                .tx
                                .send(Part::failure(
                                    crate::NegotiatedProtocol::legacy()
                                        .require("collaboration")
                                        .unwrap_err(),
                                    conn.alpn(),
                                ))
                                .await
                                .unwrap();
                            conn.closed().await;
                            return;
                        }
                        Request::Watch { since } if since.sequence == 0 => {
                            started.notify_one();
                            allow_output.notified().await;
                            Response::Update(Update {
                                cursor: Cursor {
                                    session,
                                    sequence: 1,
                                },
                                change: Change::Delta(vec![Delta::Output(b"later".to_vec())]),
                                exited: false,
                                drained: false,
                                exit_code: None,
                            })
                        }
                        Request::Watch { .. } => {
                            conn.closed().await;
                            return;
                        }
                        Request::Release => Response::Ok,
                        request => panic!("unexpected request: {request:?}"),
                    };
                    message
                        .tx
                        .send(Part::End(serde_json::to_vec(&response).unwrap()))
                        .await
                        .unwrap();
                    conn.closed().await;
                });
            }
        });
        let (wake, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let mut driver = Driver::spawn_on(
            DriverConfig::new(DriverTarget::Device {
                address: server.addr(),
                key: SecretKey::generate(),
                host: server.id(),
            }),
            Arc::new(move || {
                let _ = wake.send(());
            }),
            &tokio::runtime::Handle::current(),
        );
        loop {
            notifications.recv().await.unwrap();
            driver.service().unwrap();
            if driver.status().connection == ConnectionState::Connected {
                break;
            }
        }
        watches.notified().await;
        // Drain the initial sync wake before allowing the optional watch reply.
        while notifications.try_recv().is_ok() {}
        driver.service().unwrap();
        collaboration.notify_one();
        notifications.recv().await.unwrap();
        driver.service().unwrap();
        assert_eq!(driver.status().connection, ConnectionState::Connected);
        assert_eq!(driver.status().error, None);
        output.notify_one();
        notifications.recv().await.unwrap();
        driver.service().unwrap();
        assert_eq!(driver.replica().cursor().unwrap().sequence, 1);
        assert_eq!(driver.status().connection, ConnectionState::Connected);
        // Shutdown cancels the next watch, possibly during its QUIC handshake.
        serving.abort();
        assert!(serving.await.unwrap_err().is_cancelled());
        driver.shutdown().await;
        server.close().await;
    })
    .await
    .expect("legacy collaboration driver deadline");
}
