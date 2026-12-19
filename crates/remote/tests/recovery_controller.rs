use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

mod legacy_peer;
use legacy_peer::{accept, receive, send};
use terminal_engine::{InputDelivery, InputDeliveryState, InputReceipt};
use terminal_engine_remote::{
    CHUNK, Client, DeliveryState, Error, InputStatus, Network, Request, Response, SecretKey,
    SessionId, Uuid,
    artifact::{Id, Kind, Manifest},
    mobility::RecoveryEvent,
    recovery::{Config, Controller, FailureClass, classify_failure},
};

fn network() -> Network {
    Network::direct(SecretKey::generate())
}
fn session() -> SessionId {
    serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap()
}
fn receipt(session: SessionId) -> InputStatus {
    InputStatus::Accepted {
        receipt: InputReceipt {
            session_id: session,
            start: 0,
            end: 4,
        },
        delivery: InputDelivery {
            accepted_bytes: 4,
            delivered_bytes: 4,
            state: InputDeliveryState::Delivered,
        },
    }
}
fn config() -> Config {
    Config {
        backoff: Duration::ZERO,
        timeout: Duration::from_secs(3),
        ..Config::default()
    }
}

#[test]
fn failure_classification_ignores_diagnostic_words() {
    for message in ["disconnected", "access denied", "busy", "outcome uncertain"] {
        assert_eq!(
            classify_failure(&Error::Remote(message.into())),
            FailureClass::Application
        );
        assert_eq!(
            classify_failure(&Error::Invalid(message.into())),
            FailureClass::Protocol
        );
    }
    assert_eq!(
        classify_failure(&Error::Denied),
        FailureClass::Authorization
    );
    assert_eq!(classify_failure(&Error::Busy), FailureClass::Contention);
    assert_eq!(
        classify_failure(&Error::WriterOwned),
        FailureClass::Contention
    );
    assert_eq!(
        classify_failure(&Error::Uncertain(String::new())),
        FailureClass::Uncertain
    );
    assert_eq!(
        classify_failure(&Error::Disconnected(String::new())),
        FailureClass::Transport
    );
}

#[tokio::test]
async fn protocol_boundary_failures_reconcile_without_input_or_claim_replay() {
    tokio::time::timeout(Duration::from_secs(8), async {
        for boundary in 0..3 {
            let endpoint = legacy_peer::bind(network()).await;
            let peer_endpoint = endpoint.clone();
            let selected = session();
            let input = Uuid::new_v4();
            let peer = tokio::spawn(async move {
                let (connection, mut sender, mut receiver) = accept(&peer_endpoint).await;
                assert!(matches!(receive::<Request>(&mut receiver).await, Request::Attach { session } if session == selected));
                send(&mut sender, &Response::Attached(selected)).await;
                assert!(matches!(receive::<Request>(&mut receiver).await, Request::Claim));
                send(&mut sender, &Response::Ok).await;
                assert!(matches!(receive::<Request>(&mut receiver).await, Request::Input { id, .. } if id == input));
                match boundary {
                    0 => connection.close(1u32.into(), b"lost acknowledgement"),
                    1 => {
                        // Complete frame, but evidence belongs to another session.
                        send(&mut sender, &Response::Input(receipt(session()))).await;
                        connection.closed().await;
                    }
                    _ => {
                        // Valid JSON with a response tag that cannot acknowledge input.
                        send(&mut sender, &Response::Ok).await;
                        connection.closed().await;
                    }
                }
                let (recovered, mut sender, mut receiver) = accept(&peer_endpoint).await;
                assert!(matches!(receive::<Request>(&mut receiver).await, Request::Attach { session } if session == selected));
                send(&mut sender, &Response::Attached(selected)).await;
                assert!(matches!(receive::<Request>(&mut receiver).await, Request::Receipt { id } if id == input));
                send(&mut sender, &Response::Input(receipt(selected))).await;
                // No automatic Claim or Input may precede this explicit read.
                assert!(matches!(receive::<Request>(&mut receiver).await, Request::List));
                send(&mut sender, &Response::Sessions(vec![selected])).await;
                assert!(matches!(receive::<Request>(&mut receiver).await, Request::Claim));
                send(&mut sender, &Response::Ok).await;
                recovered.closed().await;
            });
            let client = Client::connect(network(), endpoint.addr()).await.unwrap();
            let controller = Controller::attach(client.clone(), selected, config()).await.unwrap();
            controller.claim_writer().await.unwrap();
            assert!(matches!(controller.call(Request::Input { id: input, bytes: b"once".to_vec() }).await,
                Err(Error::Uncertain(_))));
            assert_eq!(controller.inputs()[0].state, DeliveryState::Accepted);
            assert!(matches!(controller.call(Request::Input { id: input, bytes: b"once".to_vec() }).await,
                Err(Error::Invalid(_))));
            assert!(matches!(controller.call(Request::List).await.unwrap(), Response::Sessions(_)));
            assert_eq!(client.diagnostics().await["commands"]["writer"], "unclaimed");
            assert!(matches!(controller.call(Request::Claim).await, Err(Error::Invalid(_))));
            controller.claim_writer().await.unwrap();
            client.close().await;
            peer.await.unwrap();
            endpoint.close().await;
        }
    }).await.expect("boundary recovery deadline");
}

#[tokio::test]
async fn cancellation_reconciles_multiple_outstanding_uuids_without_resend() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let endpoint = legacy_peer::bind(network()).await;
        let peer_endpoint = endpoint.clone();
        let selected = session();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let (observed, received) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let (connection, mut sender, mut receiver) = accept(&peer_endpoint).await;
            assert!(matches!(receive::<Request>(&mut receiver).await, Request::Attach { .. }));
            send(&mut sender, &Response::Attached(selected)).await;
            assert!(matches!(receive::<Request>(&mut receiver).await, Request::Input { id, .. } if id == first));
            observed.send(()).unwrap();
            connection.closed().await;
            let (recovered, mut sender, mut receiver) = accept(&peer_endpoint).await;
            assert!(matches!(receive::<Request>(&mut receiver).await, Request::Attach { .. }));
            send(&mut sender, &Response::Attached(selected)).await;
            for _ in 0..2 {
                let Request::Receipt { id } = receive::<Request>(&mut receiver).await else { panic!("input replayed") };
                let status = if id == first { receipt(selected) } else {
                    assert_eq!(id, second);
                    InputStatus::Unknown
                };
                send(&mut sender, &Response::Input(status)).await;
            }
            recovered.closed().await;
        });
        let client = Client::connect(network(), endpoint.addr()).await.unwrap();
        let controller = Controller::attach(client.clone(), selected, config()).await.unwrap();
        let mut active = Box::pin(controller.call(Request::Input { id: first, bytes: b"once".to_vec() }));
        tokio::select! {
            result = &mut active => panic!("input completed without reply: {result:?}"),
            result = received => result.unwrap(),
        }
        let mut queued = Box::pin(controller.call(Request::Input { id: second, bytes: b"never sent".to_vec() }));
        tokio::select! { biased;
            result = &mut queued => panic!("queued input completed: {result:?}"),
            () = std::future::ready(()) => {},
        }
        assert_eq!(controller.inputs().iter().filter(|input| input.state == DeliveryState::Pending).count(), 2);
        drop((active, queued));
        controller.recover(RecoveryEvent::Retry).await.unwrap();
        let inputs = controller.inputs();
        assert_eq!(inputs.iter().find(|input| input.id == first).unwrap().state, DeliveryState::Accepted);
        assert_eq!(inputs.iter().find(|input| input.id == second).unwrap().state, DeliveryState::Uncertain);
        assert!(matches!(&inputs.iter().find(|input| input.id == second).unwrap().receipt, Some(InputStatus::Unknown)));
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    }).await.expect("multiple UUID recovery deadline");
}

#[tokio::test]
async fn artifact_recovery_keeps_verified_ranges_and_the_original_manifest() {
    tokio::time::timeout(Duration::from_secs(6), async {
        let endpoint = legacy_peer::bind(network()).await;
        let peer_endpoint = endpoint.clone();
        let selected = session();
        let bytes = Arc::new(vec![42; CHUNK * 2 + 7]);
        let digest = |bytes: &[u8]| Id(*blake3::hash(bytes).as_bytes());
        let manifest = Manifest {
            session: selected,
            kind: Kind::Checkpoint,
            id: digest(&bytes),
            size: bytes.len() as u64,
            chunks: bytes.chunks(CHUNK).map(digest).collect(),
        };
        let requests = Arc::new(Mutex::new(Vec::new()));
        let peer_requests = requests.clone();
        let peer_bytes = bytes.clone();
        let expected = manifest.clone();
        let peer = tokio::spawn(async move {
            for attempt in 0..3 {
                let (connection, mut sender, mut receiver) = accept(&peer_endpoint).await;
                assert!(matches!(
                    receive::<Request>(&mut receiver).await,
                    Request::Attach { .. }
                ));
                send(&mut sender, &Response::Attached(selected)).await;
                loop {
                    let Request::Artifact { id, offset } = receive::<Request>(&mut receiver).await
                    else {
                        panic!("export restarted")
                    };
                    assert_eq!(id, expected.id);
                    peer_requests.lock().unwrap().push(offset);
                    if attempt < 2 && offset == CHUNK as u64 {
                        connection.close(1u32.into(), b"interrupted range");
                        break;
                    }
                    let start = offset as usize;
                    let end = (start + CHUNK).min(peer_bytes.len());
                    send(
                        &mut sender,
                        &Response::Artifact(terminal_engine_remote::artifact::Range {
                            id,
                            offset,
                            bytes: peer_bytes[start..end].to_vec(),
                        }),
                    )
                    .await;
                    if end == peer_bytes.len() {
                        connection.closed().await;
                        return;
                    }
                }
            }
        });
        let client = Client::connect(network(), endpoint.addr()).await.unwrap();
        let controller = Controller::attach(client.clone(), selected, config())
            .await
            .unwrap();
        let mut destination = tempfile::tempfile().unwrap();
        controller
            .download_artifact(&manifest, &mut destination)
            .await
            .unwrap();
        use std::io::{Read, Seek, SeekFrom};
        destination.seek(SeekFrom::Start(0)).unwrap();
        let mut stored = Vec::new();
        destination.read_to_end(&mut stored).unwrap();
        assert_eq!(stored, *bytes);
        assert_eq!(
            *requests.lock().unwrap(),
            vec![
                0,
                CHUNK as u64,
                CHUNK as u64,
                CHUNK as u64,
                CHUNK as u64 * 2
            ]
        );
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    })
    .await
    .expect("artifact recovery deadline");
}
