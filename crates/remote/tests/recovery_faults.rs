#![cfg(unix)]

use std::{process::Command, sync::Arc, time::Duration};

mod legacy_peer;
use legacy_peer::{accept, receive, send};
use terminal_engine_remote::{
    Access, Client, Error, Host, InputStatus, Launch, Lifecycle, Network, Request, Response,
    SecretKey, Server, TERMINAL_ALPN, Uuid,
};

fn network() -> Network {
    Network::direct(SecretKey::generate())
}

fn host(count: usize) -> Host {
    Host::new(
        (0..count)
            .map(|_| Launch {
                command: Command::new("/bin/cat"),
                options: Default::default(),
                history: None,
            })
            .collect(),
    )
    .unwrap()
}

fn accepted(response: Response) -> terminal_engine::InputReceipt {
    let Response::Input(InputStatus::Accepted { receipt, .. }) = response else {
        panic!("expected accepted input, got {response:?}")
    };
    receipt
}

async fn forward(client: &Client, request: Request) -> Response {
    match client.call(request).await {
        Ok(response) => response,
        Err(Error::Uncertain(message)) => Response::Uncertain(message),
        Err(error) => Response::Failure(error.to_string()),
    }
}

#[tokio::test]
async fn lost_receipt_recovers_real_host_evidence_without_replaying_input() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let upstream_network = network();
        let server = Server::bind(
            network(),
            host(1),
            [(upstream_network.secret.public(), Access::ALL)].into(),
            None,
        )
        .await
        .unwrap();
        let upstream = Client::connect(upstream_network, server.addr())
            .await
            .unwrap();
        let endpoint = legacy_peer::bind(network()).await;
        let addr = endpoint.addr();
        let peer_endpoint = endpoint.clone();
        let (recorded, original) = tokio::sync::oneshot::channel();
        let bridge = tokio::spawn(async move {
            let (connection, mut send_stream, mut recv) = accept(&peer_endpoint).await;
            loop {
                let request = receive::<Request>(&mut recv).await;
                let input = matches!(request, Request::Input { .. });
                let response = upstream.call(request).await.unwrap();
                if input {
                    // The real host accepted this input. Discard only its receipt.
                    recorded.send(accepted(response)).unwrap();
                    connection.close(1u32.into(), b"injected lost receipt");
                    break;
                }
                send(&mut send_stream, &response).await;
            }
            // Retire the real host attachment before forwarding the recovered link.
            upstream.reconnect().await.unwrap();
            let (connection, mut send_stream, mut recv) = accept(&peer_endpoint).await;
            let attachment = receive::<Request>(&mut recv).await;
            assert!(matches!(attachment, Request::Attach { .. }));
            send(&mut send_stream, &forward(&upstream, attachment).await).await;
            let receipt = receive::<Request>(&mut recv).await;
            assert!(matches!(receipt, Request::Receipt { .. }));
            send(&mut send_stream, &forward(&upstream, receipt).await).await;
            for _ in 0..4 {
                let request = receive::<Request>(&mut recv).await;
                send(&mut send_stream, &forward(&upstream, request).await).await;
            }
            connection.closed().await;
            upstream.close().await;
        });
        let client = Client::connect(network(), addr).await.unwrap();
        let Response::Sessions(sessions) = client.call(Request::List).await.unwrap() else {
            panic!("expected host sessions")
        };
        client
            .call(Request::Attach {
                session: sessions[0],
            })
            .await
            .unwrap();
        client.call(Request::Claim).await.unwrap();
        let id = Uuid::new_v4();
        let bytes = b"only once\n".to_vec();
        assert!(matches!(
            client
                .call(Request::Input {
                    id,
                    bytes: bytes.clone()
                })
                .await,
            Err(Error::Uncertain(_))
        ));
        let original = original.await.unwrap();
        assert_eq!(
            client.diagnostics().await["commands"]["input"]["state"],
            "uncertain"
        );
        let recovered = accepted(client.call(Request::Receipt { id }).await.unwrap());
        assert_eq!(recovered, original);
        assert_eq!(
            client.diagnostics().await["commands"]["input"]["state"],
            "accepted"
        );
        // Recovery restores neither the old writer nor permission for a fresh write.
        assert!(matches!(
            client
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"denied\n".to_vec()
                })
                .await,
            Err(Error::Remote(_))
        ));
        assert_eq!(
            accepted(client.call(Request::Input { id, bytes }).await.unwrap()),
            original
        );
        client.call(Request::Claim).await.unwrap();
        let next = accepted(
            client
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"next\n".to_vec(),
                })
                .await
                .unwrap(),
        );
        // Receipt offsets measure PTY admission, not just the number of RPC replies.
        assert_eq!(next.start, original.end);
        client.close().await;
        bridge.await.unwrap();
        endpoint.close().await;
        server.shutdown().await;
    })
    .await
    .expect("lost receipt recovery deadline");
}

#[tokio::test]
async fn replacement_retires_only_the_proven_predecessor_before_replying() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let key = SecretKey::generate();
        let host = Arc::new(host(2));
        let endpoint = network().bind().await.unwrap();
        let server = Server::on_shared_endpoint(
            endpoint.clone(),
            host.clone(),
            [(key.public(), Access::ALL)].into(),
            None,
        )
        .unwrap();
        let sessions = server.sessions().await.unwrap();
        let first_endpoint = Network::direct(key.clone()).bind().await.unwrap();
        let first = first_endpoint
            .connect(server.addr(), TERMINAL_ALPN)
            .await
            .unwrap();
        let (mut first_send, mut first_recv) = first.open_bi().await.unwrap();
        send(
            &mut first_send,
            &Request::Attach {
                session: sessions[0],
            },
        )
        .await;
        assert!(matches!(
            receive::<Response>(&mut first_recv).await,
            Response::Attached(_)
        ));
        send(&mut first_send, &Request::Claim).await;
        assert!(matches!(
            receive::<Response>(&mut first_recv).await,
            Response::Ok
        ));
        let predecessor = host.writer(sessions[0]).await.unwrap().unwrap();
        let mut binding = [0; 32];
        first
            .export_keying_material(&mut binding, b"EXPORTER-terminal-engine-replace-v1", b"")
            .unwrap();
        // Another tab on the same authenticated device must keep its own lease.
        let other = Client::connect(Network::direct(key.clone()), server.addr())
            .await
            .unwrap();
        other
            .call(Request::Attach {
                session: sessions[1],
            })
            .await
            .unwrap();
        other.call(Request::Claim).await.unwrap();
        let other_writer = host.writer(sessions[1]).await.unwrap().unwrap();
        let replacement_endpoint = Network::direct(key).bind().await.unwrap();
        let replacement = replacement_endpoint
            .connect(server.addr(), TERMINAL_ALPN)
            .await
            .unwrap();
        let (mut replacement_send, mut replacement_recv) = replacement.open_bi().await.unwrap();
        send(
            &mut replacement_send,
            &serde_json::json!({"predecessor": binding}),
        )
        .await;
        assert!(matches!(
            receive::<Response>(&mut replacement_recv).await,
            Response::Sessions(_)
        ));
        // The reply is a cleanup barrier, including when no attachment is restored.
        assert_eq!(host.writer(sessions[0]).await.unwrap(), None);
        assert_eq!(host.writer(sessions[1]).await.unwrap(), Some(other_writer));
        assert!(
            !server
                .active()
                .iter()
                .any(|active| active.id == predecessor)
        );
        first.closed().await;
        accepted(
            other
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"still authorized\n".to_vec(),
                })
                .await
                .unwrap(),
        );
        replacement.close(0u32.into(), b"test complete");
        other.close().await;
        first_endpoint.close().await;
        replacement_endpoint.close().await;
        server.shutdown().await;
        endpoint.close().await;
    })
    .await
    .expect("exact predecessor cleanup deadline");
}

#[tokio::test]
async fn concurrent_attachment_and_resume_preserve_only_observed_authority() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let client_network = network();
        let server = Server::bind(
            network(),
            host(2),
            [(client_network.secret.public(), Access::ALL)].into(),
            None,
        )
        .await
        .unwrap();
        let client = Client::connect(client_network, server.addr())
            .await
            .unwrap();
        let sessions = server.sessions().await.unwrap();
        let (first, second) = tokio::join!(
            client.call(Request::Attach {
                session: sessions[0]
            }),
            client.call(Request::Attach {
                session: sessions[1]
            }),
        );
        assert!(matches!(first.unwrap(), Response::Attached(session) if session == sessions[0]));
        assert!(matches!(second.unwrap(), Response::Attached(session) if session == sessions[1]));
        let Response::Update(update) = client.call(Request::Sync { since: None }).await.unwrap()
        else {
            panic!("expected attached session")
        };
        let selected = update.cursor.session;
        assert_eq!(server.active().len(), 1);
        assert_eq!(server.active()[0].session, Some(selected));
        client.call(Request::Claim).await.unwrap();
        client
            .call(Request::AttachControlled {
                session: selected,
                write: false,
                expires: None,
            })
            .await
            .unwrap();
        assert_eq!(
            client.diagnostics().await["commands"]["writer"],
            "unclaimed"
        );
        assert!(client.call(Request::Claim).await.is_err());
        // Switching away creates a new attachment without the old restriction.
        let session = *sessions
            .iter()
            .find(|session| **session != selected)
            .unwrap();
        client.call(Request::Attach { session }).await.unwrap();
        client.call(Request::Claim).await.unwrap();
        let generation = client.generation();
        client.resume().await.unwrap();
        assert_eq!(client.generation(), generation);
        assert_eq!(client.diagnostics().await["commands"]["writer"], "claimed");
        accepted(
            client
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"healthy\n".to_vec(),
                })
                .await
                .unwrap(),
        );
        let mut lifecycle = client.subscribe_lifecycle();
        assert!(server.disconnect(server.active()[0].id));
        lifecycle
            .wait_for(|state| *state == Lifecycle::Disconnected)
            .await
            .unwrap();
        client.resume().await.unwrap();
        assert!(client.generation() > generation);
        let Response::Update(update) = client.call(Request::Sync { since: None }).await.unwrap()
        else {
            panic!("expected resumed session")
        };
        assert_eq!(update.cursor.session, session);
        assert_eq!(
            client.diagnostics().await["commands"]["writer"],
            "unclaimed"
        );
        assert!(
            client
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"must not replay\n".to_vec()
                })
                .await
                .is_err()
        );
        client.call(Request::Claim).await.unwrap();
        client.close().await;
        server.shutdown().await;
    })
    .await
    .expect("concurrent attachment and resume deadline");
}

#[tokio::test]
async fn cancelling_a_queued_mutation_does_not_cancel_the_active_exchange() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let endpoint = legacy_peer::bind(network()).await;
        let addr = endpoint.addr();
        let peer_endpoint = endpoint.clone();
        let (observed, received) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let (connection, mut send_stream, mut recv) = accept(&peer_endpoint).await;
            assert!(matches!(receive::<Request>(&mut recv).await, Request::List));
            observed.send(()).unwrap();
            released.await.unwrap();
            send(&mut send_stream, &Response::Sessions(Vec::new())).await;
            assert!(matches!(receive::<Request>(&mut recv).await, Request::List));
            send(&mut send_stream, &Response::Sessions(Vec::new())).await;
            connection.closed().await;
        });
        let client = Client::connect(network(), addr).await.unwrap();
        let mut active = Box::pin(client.call(Request::List));
        tokio::select! {
            result = &mut active => panic!("exchange completed before release: {result:?}"),
            result = received => result.unwrap(),
        }
        let mut queued = Box::pin(client.call(Request::Input {
            id: Uuid::new_v4(),
            bytes: b"never sent".to_vec(),
        }));
        tokio::select! {
            biased;
            result = &mut queued => panic!("queued mutation completed: {result:?}"),
            () = std::future::ready(()) => {},
        }
        drop(queued);
        release.send(()).unwrap();
        assert!(matches!(active.await.unwrap(), Response::Sessions(_)));
        client.call(Request::List).await.unwrap();
        assert!(client.diagnostics().await["commands"]["input"].is_null());
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    })
    .await
    .expect("queued cancellation deadline");
}

#[tokio::test]
async fn reconnect_without_saved_attachment_proves_its_predecessor() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let endpoint = legacy_peer::bind(network()).await;
        let addr = endpoint.addr();
        let peer_endpoint = endpoint.clone();
        let peer = tokio::spawn(async move {
            let (previous, _send, _recv) = accept(&peer_endpoint).await;
            let mut binding = [0; 32];
            previous
                .export_keying_material(&mut binding, b"EXPORTER-terminal-engine-replace-v1", b"")
                .unwrap();
            previous.closed().await;
            let replacement = peer_endpoint.accept().await.unwrap().await.unwrap();
            let (mut send_stream, mut recv) = replacement.accept_bi().await.unwrap();
            assert_eq!(
                receive::<serde_json::Value>(&mut recv).await,
                serde_json::json!({"predecessor": binding}),
            );
            send(&mut send_stream, &Response::Sessions(Vec::new())).await;
            replacement.closed().await;
        });
        let client = Client::connect(network(), addr).await.unwrap();
        client.reconnect().await.unwrap();
        assert_eq!(client.diagnostics().await["commands"]["attached"], false);
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    })
    .await
    .expect("unacknowledged attachment replacement deadline");
}

#[tokio::test]
async fn cancelled_real_server_watches_release_auxiliary_capacity() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let client_network = network();
        let server = Server::bind(
            network(),
            host(1),
            [(client_network.secret.public(), Access::ALL)].into(),
            None,
        )
        .await
        .unwrap();
        let session = server.sessions().await.unwrap()[0];
        let endpoint = client_network.bind().await.unwrap();
        let connection = endpoint
            .connect(server.addr(), TERMINAL_ALPN)
            .await
            .unwrap();
        let (mut commands, mut responses) = connection.open_bi().await.unwrap();
        send(&mut commands, &Request::Attach { session }).await;
        assert!(matches!(
            receive::<Response>(&mut responses).await,
            Response::Attached(_)
        ));
        send(&mut commands, &Request::Claim).await;
        assert!(matches!(
            receive::<Response>(&mut responses).await,
            Response::Ok
        ));
        send(&mut commands, &Request::Sync { since: None }).await;
        let Response::Update(update) = receive::<Response>(&mut responses).await else {
            panic!("expected current cursor")
        };
        // Exceed the server's simultaneous auxiliary capacity with abandoned reads.
        for _ in 0..12 {
            let (mut sender, receiver) = connection.open_bi().await.unwrap();
            send(
                &mut sender,
                &Request::Watch {
                    since: update.cursor,
                },
            )
            .await;
            drop(sender);
            drop(receiver);
        }
        let (mut watch_send, mut watch_recv) = connection.open_bi().await.unwrap();
        send(
            &mut watch_send,
            &Request::Watch {
                since: update.cursor,
            },
        )
        .await;
        send(
            &mut commands,
            &Request::Input {
                id: Uuid::new_v4(),
                bytes: b"progress\n".to_vec(),
            },
        )
        .await;
        accepted(receive::<Response>(&mut responses).await);
        let Response::Update(next) = receive::<Response>(&mut watch_recv).await else {
            panic!("expected progress after cancelled watches")
        };
        assert_eq!(next.cursor.session, session);
        assert!(next.cursor.sequence > update.cursor.sequence);
        assert!(connection.close_reason().is_none());
        connection.close(0u32.into(), b"test complete");
        endpoint.close().await;
        server.shutdown().await;
    })
    .await
    .expect("cancelled watch capacity recovery deadline");
}

#[tokio::test]
async fn cancelling_reconnect_closes_setup_and_preserves_recovery() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let endpoint = legacy_peer::bind(network()).await;
        let addr = endpoint.addr();
        let peer_endpoint = endpoint.clone();
        let (observed, received) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let (previous, _send, _recv) = accept(&peer_endpoint).await;
            previous.closed().await;
            let setup = peer_endpoint.accept().await.unwrap().await.unwrap();
            let (_send, mut recv) = setup.accept_bi().await.unwrap();
            receive::<serde_json::Value>(&mut recv).await;
            observed.send(()).unwrap();
            // Cancellation must close an unpublished transport, not leave it idle.
            setup.closed().await;
            let (recovered, mut send_stream, mut recv) = accept(&peer_endpoint).await;
            assert!(matches!(receive::<Request>(&mut recv).await, Request::List));
            send(&mut send_stream, &Response::Sessions(Vec::new())).await;
            recovered.closed().await;
        });
        let client = Client::connect(network(), addr).await.unwrap();
        let mut reconnect = Box::pin(client.reconnect());
        tokio::select! {
            result = &mut reconnect => panic!("setup completed without a reply: {result:?}"),
            result = received => result.unwrap(),
        }
        assert_eq!(client.lifecycle(), Lifecycle::Reconnecting);
        drop(reconnect);
        assert_eq!(client.lifecycle(), Lifecycle::Disconnected);
        assert!(matches!(
            client.call(Request::List).await.unwrap(),
            Response::Sessions(_)
        ));
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    })
    .await
    .expect("cancelled reconnect recovery deadline");
}

#[tokio::test]
async fn closing_shared_client_interrupts_reconnect_and_queued_calls() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let endpoint = legacy_peer::bind(network()).await;
        let peer_endpoint = endpoint.clone();
        let (observed, received) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let (previous, _send, _recv) = accept(&peer_endpoint).await;
            previous.closed().await;
            let setup = peer_endpoint.accept().await.unwrap().await.unwrap();
            let (_send, mut recv) = setup.accept_bi().await.unwrap();
            receive::<serde_json::Value>(&mut recv).await;
            observed.send(()).unwrap();
            setup.closed().await;
        });
        let owned_endpoint = network().bind().await.unwrap();
        let client = Client::connect_on(owned_endpoint.clone(), endpoint.addr())
            .await
            .unwrap();
        let mut reconnect = Box::pin(client.reconnect());
        tokio::select! {
            result = &mut reconnect => panic!("setup completed without a reply: {result:?}"),
            result = received => result.unwrap(),
        }
        let mut queued = Box::pin(client.call(Request::List));
        tokio::select! { biased;
            result = &mut queued => panic!("queued read completed: {result:?}"),
            () = std::future::ready(()) => {},
        }
        let ((), replacement, queued) = tokio::join!(client.close(), reconnect, queued);
        assert!(replacement.is_err());
        assert!(queued.is_err());
        assert_eq!(client.lifecycle(), Lifecycle::Closed);
        assert!(!owned_endpoint.is_closed());
        peer.await.unwrap();
        owned_endpoint.close().await;
        endpoint.close().await;
    })
    .await
    .expect("shared client close deadline");
}
