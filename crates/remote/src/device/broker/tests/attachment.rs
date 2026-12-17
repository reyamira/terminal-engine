use super::*;

#[tokio::test]
async fn cached_attach_preserves_live_writers_but_never_restores_disconnected_leases() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let f = Fixture::new().await;
        let session = f.sessions[0];
        f.call(f.app, session, Request::Claim).await.unwrap();
        let live = f
            .server
            .active()
            .into_iter()
            .find(|live| live.session == Some(session))
            .unwrap();
        f.call(f.other, session, Request::Attach { session })
            .await
            .unwrap();
        assert!(f.server.active().iter().any(|active| active.id == live.id));
        f.call(
            f.app,
            session,
            Request::Resize {
                columns: 90,
                rows: 24,
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            f.call(f.other, session, Request::Claim).await,
            Err(Error::Busy)
        ));

        let client = f.broker.state.lock().unwrap().slots[&(f.host.addr.id, Some(session), None)]
            .client
            .get()
            .unwrap()
            .clone();
        client.disconnect().await;
        assert!(matches!(
            f.call(f.other, session, Request::Attach { session }).await.unwrap(),
            Response::Attached(attached) if attached == session
        ));
        for request in [
            Request::Input {
                id: Uuid::new_v4(),
                bytes: b"stale".to_vec(),
            },
            Request::Resize {
                columns: 91,
                rows: 24,
            },
            Request::Release,
        ] {
            assert!(matches!(
                f.call(f.app, session, request).await,
                Err(Error::Denied)
            ));
        }
        let Response::Update(update) = f
            .call(f.other, session, Request::Sync { since: None })
            .await
            .unwrap()
        else {
            panic!("expected restored attachment")
        };
        assert_eq!(update.cursor.session, session);
        f.call(f.other, session, Request::Claim).await.unwrap();
        f.call(
            f.other,
            session,
            Request::Resize {
                columns: 92,
                rows: 24,
            },
        )
        .await
        .unwrap();
        f.finish().await;
    })
    .await
    .unwrap();
}

enum OwnerEvent {
    Pump,
    Share(bool, oneshot::Sender<()>),
    Bytes(oneshot::Sender<u64>),
    Stop,
}

struct Owner {
    events: std::sync::mpsc::Sender<OwnerEvent>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Owner {
    async fn new() -> (Host, SessionId, Self) {
        let (events, receive) = std::sync::mpsc::channel();
        let (ready, initialized) = oneshot::channel();
        let wake = events.clone();
        let thread = std::thread::spawn(move || {
            let source = terminal_engine::Session::spawn_command(
                Default::default(),
                Command::new("/bin/cat"),
            )
            .unwrap();
            let session = source.id();
            let mut sessions = HashMap::from([(session, source)]);
            let (host, mut embedded) = Host::embedded_with_waker(Arc::new(move || {
                let _ = wake.send(OwnerEvent::Pump);
            }));
            embedded.share(&mut sessions, session).unwrap();
            assert!(ready.send((host, session)).is_ok());
            while let Ok(event) = receive.recv() {
                match event {
                    OwnerEvent::Pump => embedded.pump(&mut sessions).unwrap(),
                    OwnerEvent::Share(shared, reply) => {
                        if shared {
                            embedded.share(&mut sessions, session).unwrap();
                        } else {
                            assert!(embedded.unshare(session));
                        }
                        let _ = reply.send(());
                    }
                    OwnerEvent::Bytes(reply) => {
                        let bytes = sessions[&session]
                            .transport_diagnostics()
                            .unwrap()
                            .accepted_input_bytes;
                        let _ = reply.send(bytes);
                    }
                    OwnerEvent::Stop => break,
                }
            }
        });
        let (host, session) = initialized.await.unwrap();
        (
            host,
            session,
            Self {
                events,
                thread: Some(thread),
            },
        )
    }

    async fn share(&self, shared: bool) {
        let (send, receive) = oneshot::channel();
        self.events.send(OwnerEvent::Share(shared, send)).unwrap();
        receive.await.unwrap();
    }

    async fn bytes(&self) -> u64 {
        let (send, receive) = oneshot::channel();
        self.events.send(OwnerEvent::Bytes(send)).unwrap();
        receive.await.unwrap()
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.events.send(OwnerEvent::Stop);
        self.thread.take().unwrap().join().unwrap();
    }
}

#[tokio::test]
async fn cached_attach_revalidates_unshared_sessions_and_reshare_requires_an_explicit_claim() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (host, session, owner) = Owner::new().await;
        let key = SecretKey::generate();
        let endpoint = Network::direct(key.clone()).bind().await.unwrap();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            host,
            [(key.public(), Access::ALL)].into(),
            None,
        )
        .await
        .unwrap();
        let contact = Contact {
            name: "embedded".into(),
            addr: server.addr(),
        };
        let f = Fixture {
            broker: Broker::new(endpoint),
            server,
            host: contact,
            app: SecretKey::generate().public(),
            other: SecretKey::generate().public(),
            sessions: vec![session],
        };
        f.call(f.app, session, Request::Claim).await.unwrap();
        let id = Uuid::new_v4();
        let Response::Input(InputStatus::Accepted { receipt, .. }) = f
            .call(
                f.app,
                session,
                Request::Input {
                    id,
                    bytes: b"once".to_vec(),
                },
            )
            .await
            .unwrap()
        else {
            panic!("expected input acceptance")
        };
        assert_eq!(owner.bytes().await, 4);
        let connection = f.server.active()[0].id;

        owner.share(false).await;
        assert!(
            f.call(f.other, session, Request::Attach { session })
                .await
                .is_err()
        );
        owner.share(true).await;
        assert!(matches!(
            f.call(f.other, session, Request::Attach { session }).await.unwrap(),
            Response::Attached(attached) if attached == session
        ));
        assert_ne!(f.server.active()[0].id, connection);
        assert!(matches!(
            f.call(
                f.app,
                session,
                Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"stale".to_vec(),
                }
            )
            .await,
            Err(Error::Denied)
        ));
        let Response::Input(InputStatus::Accepted {
            receipt: recovered, ..
        }) = f
            .call(f.app, session, Request::Receipt { id })
            .await
            .unwrap()
        else {
            panic!("expected retained receipt")
        };
        assert_eq!(receipt, recovered);
        assert_eq!(owner.bytes().await, 4);
        f.call(f.other, session, Request::Claim).await.unwrap();
        assert!(matches!(
            f.call(
                f.other,
                session,
                Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"new".to_vec(),
                }
            )
            .await
            .unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));
        assert_eq!(owner.bytes().await, 7);

        // Re-sharing can happen before any remote call observes the unshared state.
        owner.share(false).await;
        owner.share(true).await;
        f.call(f.app, session, Request::Attach { session })
            .await
            .unwrap();
        assert!(matches!(
            f.call(
                f.other,
                session,
                Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"stale-again".to_vec(),
                }
            )
            .await,
            Err(Error::Denied)
        ));
        assert_eq!(owner.bytes().await, 7);
        f.call(f.app, session, Request::Claim).await.unwrap();
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelled_cached_attach_drains_validation_and_restoration_without_reclaiming_a_writer() {
    tokio::time::timeout(Duration::from_secs(5), async {
        for cancel_during_restore in [false, true] {
            let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
            let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
            server.set_alpns(vec![crate::TERMINAL_ALPN.to_vec()]);
            let broker = Broker::new(endpoint);
            let contact = Contact { name: "held attach".into(), addr: server.addr() };
            let session: SessionId = serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap();
            let app = SecretKey::generate().public();
            let other = SecretKey::generate().public();
            let (arrived, arrival) = oneshot::channel();
            let (resume, resumed) = oneshot::channel();
            let peer = tokio::spawn({
                let server = server.clone();
                async move {
                    let connection = crate::network::accept(server.accept().await.unwrap()).await.unwrap();
                    let mut wire = crate::network::accept_stream(&connection).await.unwrap();
                    for response in [Response::Sessions(vec![session]), Response::Attached(session), Response::Ok] {
                        crate::network::receive::<Request>(&mut wire).await.unwrap();
                        crate::network::send(&mut wire, &response).await.unwrap();
                    }
                    assert!(matches!(crate::network::receive::<Request>(&mut wire).await.unwrap(), Request::View { .. }));
                    let mut pause = Some((arrived, resumed));
                    if !cancel_during_restore {
                        let (arrived, resumed) = pause.take().unwrap();
                        arrived.send(()).unwrap();
                        resumed.await.unwrap();
                    }
                    crate::network::send(&mut wire, &Response::Failure("attachment revoked".into())).await.unwrap();
                    connection.closed().await;
                    let connection = crate::network::accept(server.accept().await.unwrap()).await.unwrap();
                    let mut wire = crate::network::accept_stream(&connection).await.unwrap();
                    assert!(matches!(
                        crate::network::receive::<crate::network::Opening>(&mut wire).await.unwrap(),
                        crate::network::Opening::Replace { .. }
                    ));
                    crate::network::send(&mut wire, &Response::Sessions(vec![session])).await.unwrap();
                    assert!(matches!(crate::network::receive::<Request>(&mut wire).await.unwrap(), Request::Attach { session: attached } if attached == session));
                    if let Some((arrived, resumed)) = pause {
                        arrived.send(()).unwrap();
                        resumed.await.unwrap();
                    }
                    crate::network::send(&mut wire, &Response::Attached(session)).await.unwrap();
                    // No input or implicit Claim may precede the new app's explicit Claim.
                    assert!(matches!(crate::network::receive::<Request>(&mut wire).await.unwrap(), Request::Claim));
                    crate::network::send(&mut wire, &Response::Ok).await.unwrap();
                    assert!(matches!(crate::network::receive::<Request>(&mut wire).await.unwrap(), Request::Resize { .. }));
                    crate::network::send(&mut wire, &Response::Ok).await.unwrap();
                    connection.closed().await;
                }
            });
            let access = grant(Access::ALL, None);
            broker.call(app, &access, &contact, Some(session), Request::Claim).await.unwrap();
            let mut attach = Box::pin(broker.call(other, &access, &contact, Some(session), Request::Attach { session }));
            tokio::select! {
                _ = arrival => {}
                result = &mut attach => panic!("attach finished before cancellation: {result:?}"),
            }
            drop(attach);
            resume.send(()).unwrap();
            assert!(matches!(broker.call(app, &access, &contact, Some(session), Request::Input {
                id: Uuid::new_v4(), bytes: b"stale".to_vec(),
            }).await, Err(Error::Denied)));
            broker.call(other, &access, &contact, Some(session), Request::Claim).await.unwrap();
            broker.call(other, &access, &contact, Some(session), Request::Resize { columns: 90, rows: 24 }).await.unwrap();
            broker.shutdown().await;
            peer.await.unwrap();
            server.close().await;
        }
    }).await.unwrap();
}
