use super::*;
use crate::{Access, Host, InputStatus, Launch, Network, SecretKey, Server};
use std::{future::Future, process::Command, task::Poll, time::Duration};

mod attachment;
mod semantic;

struct Fixture {
    broker: Broker,
    server: Server,
    host: Contact,
    app: EndpointId,
    other: EndpointId,
    sessions: Vec<SessionId>,
}

fn grant(access: Access, session: Option<SessionId>) -> Grant {
    Grant {
        access,
        session,
        expires: None,
    }
}

impl Fixture {
    async fn new() -> Self {
        Self::with_sessions(2).await
    }

    async fn with_sessions(count: usize) -> Self {
        let key = SecretKey::generate();
        let endpoint = Network::direct(key.clone()).bind().await.unwrap();
        let host = Host::new(
            (0..count)
                .map(|_| Launch {
                    command: Command::new("/bin/cat"),
                    options: Default::default(),
                    history: Some(Default::default()),
                })
                .collect(),
        )
        .unwrap();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            host,
            [(key.public(), Access::ALL)].into(),
            None,
        )
        .await
        .unwrap();
        let broker = Broker::new(endpoint);
        let host = Contact {
            name: "test host".into(),
            addr: server.addr(),
        };
        let app = SecretKey::generate().public();
        let Response::Sessions(sessions) = broker
            .call(app, &grant(Access::ALL, None), &host, None, Request::List)
            .await
            .unwrap()
        else {
            panic!("expected sessions")
        };
        Self {
            broker,
            server,
            host,
            app,
            other: SecretKey::generate().public(),
            sessions,
        }
    }

    async fn call(
        &self,
        app: EndpointId,
        session: SessionId,
        request: Request,
    ) -> Result<Response> {
        self.broker
            .call(
                app,
                &grant(Access::ALL, None),
                &self.host,
                Some(session),
                request,
            )
            .await
    }

    async fn finish(self) {
        self.broker.shutdown().await;
        self.server.shutdown().await;
    }
}

#[tokio::test]
async fn shared_writer_and_input_receipts_remain_app_owned() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut f = Fixture::new().await;
        let session = f.sessions[0];
        f.call(f.app, session, Request::Claim).await.unwrap();
        let id = Uuid::new_v4();
        let event = terminal_engine::KeyInput {
            action: terminal_engine::KeyAction::Press,
            physical_key: terminal_engine::PhysicalKey::Enter,
            modifiers: 0,
            consumed_modifiers: 0,
            unshifted_codepoint: None,
            text: String::new(),
            composing: false,
        };
        assert!(matches!(
            f.broker
                .call(
                    f.app,
                    &grant(Access::READ_ONLY, None),
                    &f.host,
                    Some(session),
                    Request::Key {
                        id,
                        event: event.clone()
                    },
                )
                .await,
            Err(Error::Denied)
        ));
        assert!(matches!(
            f.call(
                f.app,
                session,
                Request::Key {
                    id,
                    event: event.clone(),
                }
            )
            .await
            .unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));
        assert!(matches!(
            f.call(f.other, session, Request::Receipt { id })
                .await
                .unwrap(),
            Response::Input(InputStatus::Unknown)
        ));
        for request in [
            Request::Release,
            Request::Input {
                id,
                bytes: b"second\n".to_vec(),
            },
            Request::Key {
                id,
                event: event.clone(),
            },
            Request::Resize {
                columns: 90,
                rows: 25,
            },
        ] {
            assert!(matches!(
                f.call(f.other, session, request).await,
                Err(Error::Denied)
            ));
        }
        assert!(matches!(
            f.call(f.other, session, Request::Claim).await,
            Err(Error::Busy)
        ));
        f.call(f.app, session, Request::Release).await.unwrap();
        f.call(f.other, session, Request::Claim).await.unwrap();
        assert!(matches!(
            f.call(
                f.other,
                session,
                Request::Input {
                    id,
                    bytes: b"second\n".to_vec()
                }
            )
            .await
            .unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));
        // Revocation must release the shared connection's lease, not just clear
        // a local owner field or close the shared endpoint.
        f.broker.revoke(f.other).await;
        f.call(f.app, session, Request::Claim).await.unwrap();
        f.broker.forget(f.host.addr.id).await;
        assert!(matches!(
            f.broker
                .call(
                    f.app,
                    &grant(Access::ALL, None),
                    &f.host,
                    None,
                    Request::List
                )
                .await
                .unwrap(),
            Response::Sessions(_)
        ));
        let endpoint = f.broker.endpoint.clone();
        f.broker.shutdown().await;
        f.broker = Broker::new(endpoint);
        assert!(matches!(
            f.call(f.app, session, Request::Receipt { id })
                .await
                .unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));
        assert!(matches!(
            f.call(f.other, session, Request::Receipt { id })
                .await
                .unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));
        f.finish().await;
    })
    .await
    .unwrap();
}

async fn pending_once<T>(future: std::pin::Pin<&mut impl Future<Output = T>>) {
    let mut future = future;
    std::future::poll_fn(|cx| match future.as_mut().poll(cx) {
        Poll::Pending => Poll::Ready(()),
        Poll::Ready(_) => panic!("watch unexpectedly completed before a change"),
    })
    .await;
}

#[tokio::test]
async fn watches_do_not_retarget_or_own_the_writer_lease() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let f = Fixture::new().await;
        let session = f.sessions[0];
        let other_session = f.sessions[1];
        f.call(f.app, session, Request::Claim).await.unwrap();
        let Response::Update(update) = f
            .call(f.other, session, Request::Sync { since: None })
            .await
            .unwrap()
        else {
            panic!("expected update")
        };
        {
            let watch = f.call(
                f.other,
                session,
                Request::Watch {
                    since: update.cursor,
                },
            );
            tokio::pin!(watch);
            pending_once(watch.as_mut()).await;
            // A different slot may attach another session while this watch waits.
            f.call(
                f.other,
                other_session,
                Request::Attach {
                    session: other_session,
                },
            )
            .await
            .unwrap();
            f.call(
                f.app,
                session,
                Request::Resize {
                    columns: 91,
                    rows: 24,
                },
            )
            .await
            .unwrap();
            let Response::Update(changed) = watch.await.unwrap() else {
                panic!("expected update")
            };
            assert_eq!(changed.cursor.session, session);
        }
        let Response::Update(update) = f
            .call(f.other, session, Request::Sync { since: None })
            .await
            .unwrap()
        else {
            panic!("expected update")
        };
        {
            let watch = f.call(
                f.other,
                session,
                Request::Watch {
                    since: update.cursor,
                },
            );
            tokio::pin!(watch);
            pending_once(watch.as_mut()).await;
            // Dropping a reader must not release another app's remote writer.
        }
        f.call(
            f.app,
            session,
            Request::Resize {
                columns: 92,
                rows: 24,
            },
        )
        .await
        .unwrap();
        let Response::Update(update) = f
            .call(f.other, session, Request::Sync { since: None })
            .await
            .unwrap()
        else {
            panic!("expected update")
        };
        {
            let watch = f.call(
                f.other,
                session,
                Request::Watch {
                    since: update.cursor,
                },
            );
            tokio::pin!(watch);
            pending_once(watch.as_mut()).await;
            f.broker.revoke(f.other).await;
            assert!(matches!(watch.await, Err(Error::Denied)));
        }
        f.call(
            f.app,
            session,
            Request::Resize {
                columns: 93,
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

#[tokio::test]
async fn app_grants_filter_sessions_and_gate_every_history_fetch() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let f = Fixture::new().await;
        let session = f.sessions[0];
        let restricted = grant(Access::READ_ONLY, Some(session));
        let Response::Sessions(sessions) = f
            .broker
            .call(f.app, &restricted, &f.host, None, Request::List)
            .await
            .unwrap()
        else {
            panic!("expected sessions")
        };
        assert_eq!(sessions, [session]);
        let Response::Export(manifest) = f
            .call(
                f.other,
                session,
                Request::Export {
                    kind: crate::artifact::Kind::Checkpoint,
                },
            )
            .await
            .unwrap()
        else {
            panic!("expected export")
        };
        for request in [
            Request::Export {
                kind: crate::artifact::Kind::Checkpoint,
            },
            Request::Artifact {
                id: manifest.id,
                offset: 0,
            },
        ] {
            assert!(matches!(
                f.broker
                    .call(f.app, &restricted, &f.host, Some(session), request)
                    .await,
                Err(Error::Denied)
            ));
        }
        for request in [
            Request::Attach {
                session: f.sessions[1],
            },
            Request::Claim,
            Request::Checkpoint,
            Request::History {
                after: None,
                limit: 1,
            },
            Request::Download {
                name: "private".into(),
                offset: 0,
            },
            Request::Upload {
                name: "private".into(),
                offset: 0,
                bytes: vec![],
                finish: true,
            },
        ] {
            assert!(matches!(
                f.broker
                    .call(f.app, &restricted, &f.host, Some(session), request)
                    .await,
                Err(Error::Denied) | Err(Error::Invalid(_))
            ));
        }
        let expired = Grant {
            expires: Some(now()),
            ..grant(Access::ALL, None)
        };
        assert!(matches!(
            f.broker
                .call(f.app, &expired, &f.host, None, Request::List)
                .await,
            Err(Error::Denied)
        ));
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn scoped_observers_get_visible_full_updates_through_broad_host_grants() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let f = Fixture::new().await;
        let session = f.sessions[0];
        f.call(f.app, session, Request::Claim).await.unwrap();
        let restricted = grant(Access::READ_ONLY, Some(session));
        let Response::Update(initial) = f
            .broker
            .call(
                f.other,
                &restricted,
                &f.host,
                Some(session),
                Request::Sync { since: None },
            )
            .await
            .unwrap()
        else {
            panic!("expected update")
        };
        f.call(
            f.app,
            session,
            Request::Resize {
                columns: 94,
                rows: 24,
            },
        )
        .await
        .unwrap();
        let Response::Update(changed) = f
            .broker
            .call(
                f.other,
                &restricted,
                &f.host,
                Some(session),
                Request::Sync {
                    since: Some(initial.cursor),
                },
            )
            .await
            .unwrap()
        else {
            panic!("expected update")
        };
        assert!(matches!(changed.change, crate::Change::Full(_)));
        let current = {
            let watch = f.broker.call(
                f.other,
                &restricted,
                &f.host,
                Some(session),
                Request::Watch {
                    since: changed.cursor,
                },
            );
            tokio::pin!(watch);
            pending_once(watch.as_mut()).await;
            f.call(
                f.app,
                session,
                Request::Resize {
                    columns: 95,
                    rows: 24,
                },
            )
            .await
            .unwrap();
            let Response::Update(changed) = watch.await.unwrap() else {
                panic!("expected update")
            };
            assert_eq!(changed.cursor.session, session);
            assert!(matches!(changed.change, crate::Change::Full(_)));
            changed
        };
        let expiring = Grant {
            expires: Some(now() + 1),
            ..restricted
        };
        assert!(matches!(
            f.broker
                .call(
                    f.other,
                    &expiring,
                    &f.host,
                    Some(session),
                    Request::Watch {
                        since: current.cursor
                    }
                )
                .await,
            Err(Error::Denied)
        ));
        // An expired observer must not cancel the shared client's active writer.
        f.call(
            f.app,
            session,
            Request::Resize {
                columns: 96,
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

#[tokio::test]
async fn file_staging_is_per_app_and_revocation_discards_partial_uploads() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let root = tempfile::tempdir().unwrap();
        let key = SecretKey::generate();
        let endpoint = Network::direct(key.clone()).bind().await.unwrap();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            Host::new(Vec::new()).unwrap(),
            [(key.public(), Access::ALL)].into(),
            Some(crate::Files::new(root.path().to_owned(), 1024).unwrap()),
        )
        .await
        .unwrap();
        let broker = Broker::new(endpoint);
        let host = Contact {
            name: "files".into(),
            addr: server.addr(),
        };
        let app = SecretKey::generate().public();
        let other = SecretKey::generate().public();
        let access = grant(Access::ALL, None);
        let upload = |name: &str, offset, bytes: &[u8], finish| Request::Upload {
            name: name.into(),
            offset,
            bytes: bytes.to_vec(),
            finish,
        };
        broker
            .call(
                app,
                &access,
                &host,
                None,
                upload("private", 0, b"private", false),
            )
            .await
            .unwrap();
        assert!(
            broker
                .call(
                    other,
                    &access,
                    &host,
                    None,
                    upload("private", 7, b"leak", true)
                )
                .await
                .is_err()
        );
        broker
            .call(
                other,
                &access,
                &host,
                None,
                upload("public", 0, b"other", true),
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read(root.path().join("public")).unwrap(), b"other");
        // Per-app idle file connections must not evict another app's staging.
        for _ in 0..HOST_SLOTS * 3 {
            let Response::Chunk { bytes, .. } = broker
                .call(
                    SecretKey::generate().public(),
                    &access,
                    &host,
                    None,
                    Request::Download {
                        name: "public".into(),
                        offset: 0,
                    },
                )
                .await
                .unwrap()
            else {
                panic!("expected download")
            };
            assert_eq!(bytes, b"other");
        }
        broker
            .call(
                app,
                &access,
                &host,
                None,
                upload("private", 7, b"tail", false),
            )
            .await
            .unwrap();
        broker.revoke(app).await;
        assert!(
            broker
                .call(
                    app,
                    &access,
                    &host,
                    None,
                    upload("private", 7, b"tail", true)
                )
                .await
                .is_err()
        );
        broker.shutdown().await;
        server.shutdown().await;
        let names = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(names, [std::ffi::OsString::from("public")]);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn idle_pool_eviction_preserves_writers_and_watches_across_many_sessions() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let f = Fixture::with_sessions(HOST_SLOTS * 3).await;
        let writer = f.sessions[0];
        let watched = f.sessions[1];
        f.call(f.app, writer, Request::Claim).await.unwrap();
        let Response::Update(update) = f
            .call(f.other, watched, Request::Sync { since: None })
            .await
            .unwrap()
        else {
            panic!("expected update")
        };
        let mut watch = Box::pin(f.call(
            f.other,
            watched,
            Request::Watch {
                since: update.cursor,
            },
        ));
        pending_once(watch.as_mut()).await;
        for &session in &f.sessions[2..] {
            f.call(f.other, session, Request::Attach { session })
                .await
                .unwrap();
            assert!(f.broker.state.lock().unwrap().slots.len() <= HOST_SLOTS);
        }
        f.call(
            f.app,
            writer,
            Request::Resize {
                columns: 90,
                rows: 24,
            },
        )
        .await
        .unwrap();
        f.call(f.other, watched, Request::Claim).await.unwrap();
        f.call(
            f.other,
            watched,
            Request::Resize {
                columns: 91,
                rows: 24,
            },
        )
        .await
        .unwrap();
        assert!(matches!(watch.await.unwrap(), Response::Update(_)));
        assert!(!f.broker.endpoint.is_closed());
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn full_pool_refuses_to_evict_writers_but_forgets_reconnected_leases() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let f = Fixture::with_sessions(HOST_SLOTS + 1).await;
        for &session in &f.sessions[..HOST_SLOTS] {
            f.call(f.app, session, Request::Claim).await.unwrap();
        }
        let extra = f.sessions[HOST_SLOTS];
        assert!(matches!(
            f.call(f.other, extra, Request::Attach { session: extra })
                .await,
            Err(Error::Busy)
        ));
        let client = f.broker.state.lock().unwrap().slots
            [&(f.host.addr.id, Some(f.sessions[0]), None)]
            .client
            .get()
            .unwrap()
            .clone();
        client.reconnect().await.unwrap();
        assert!(matches!(
            f.call(
                f.app,
                f.sessions[0],
                Request::Resize {
                    columns: 90,
                    rows: 24
                }
            )
            .await,
            Err(Error::Denied)
        ));
        f.call(f.other, extra, Request::Attach { session: extra })
            .await
            .unwrap();
        assert!(!f.broker.endpoint.is_closed());
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn admitted_reads_drain_after_cancellation_revocation_and_expiry() {
    tokio::time::timeout(Duration::from_secs(8), async {
        for mode in 0..4 {
            let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
            let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
            server.set_alpns(vec![crate::TERMINAL_ALPN.to_vec()]);
            let broker = Broker::new(endpoint);
            let contact = Contact {
                name: "held responses".into(),
                addr: server.addr(),
            };
            let session: SessionId =
                serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap();
            let app = SecretKey::generate().public();
            let reader = SecretKey::generate().public();
            let (arrived, arrival) = oneshot::channel();
            let (resume, resumed) = oneshot::channel();
            let peer = tokio::spawn({
                let server = server.clone();
                async move {
                    let connection = crate::network::accept(server.accept().await.unwrap())
                        .await
                        .unwrap();
                    let mut wire = crate::network::accept_stream(&connection).await.unwrap();
                    for response in [
                        Response::Sessions(vec![session]),
                        Response::Attached(session),
                        Response::Ok,
                    ] {
                        crate::network::receive::<Request>(&mut wire).await.unwrap();
                        crate::network::send(&mut wire, &response).await.unwrap();
                    }
                    assert!(matches!(
                        crate::network::receive::<Request>(&mut wire).await.unwrap(),
                        Request::Receipt { .. }
                    ));
                    arrived.send(()).unwrap();
                    tokio::select! {
                        _ = connection.closed() => {
                            assert_eq!(mode, 3, "reader cancelled the writer transport");
                            return;
                        }
                        result = resumed => result.unwrap(),
                    }
                    crate::network::send(&mut wire, &Response::Input(InputStatus::Unknown))
                        .await
                        .unwrap();
                    // The discarded response must be drained before this mutation.
                    assert!(matches!(
                        crate::network::receive::<Request>(&mut wire).await.unwrap(),
                        Request::Resize { columns: 90, .. }
                    ));
                    crate::network::send(&mut wire, &Response::Ok)
                        .await
                        .unwrap();
                    connection.closed().await;
                }
            });
            let access = grant(Access::ALL, None);
            broker
                .call(app, &access, &contact, Some(session), Request::Claim)
                .await
                .unwrap();
            let mut read_access = access.clone();
            if mode == 2 {
                read_access.expires = Some(now() + 1);
            }
            let mut read = Box::pin(broker.call(
                reader,
                &read_access,
                &contact,
                Some(session),
                Request::Receipt { id: Uuid::new_v4() },
            ));
            tokio::select! {
                _ = arrival => {}
                result = &mut read => panic!("read finished before admission: {result:?}"),
            }
            match mode {
                0 => drop(read),
                1 => {
                    let revoke = broker.revoke(reader);
                    tokio::pin!(revoke);
                    pending_once(revoke.as_mut()).await;
                    assert!(matches!(read.await, Err(Error::Denied)));
                    resume.send(()).unwrap();
                    revoke.await;
                    broker
                        .call(
                            app,
                            &access,
                            &contact,
                            Some(session),
                            Request::Resize {
                                columns: 90,
                                rows: 24,
                            },
                        )
                        .await
                        .unwrap();
                    broker.shutdown().await;
                    peer.await.unwrap();
                    server.close().await;
                    continue;
                }
                2 => assert!(matches!(read.await, Err(Error::Denied))),
                3 => {
                    drop(read);
                    broker.shutdown().await;
                    assert!(broker.tasks.lock().unwrap().is_empty());
                    peer.await.unwrap();
                    server.close().await;
                    continue;
                }
                _ => unreachable!(),
            }
            resume.send(()).unwrap();
            broker
                .call(
                    app,
                    &access,
                    &contact,
                    Some(session),
                    Request::Resize {
                        columns: 90,
                        rows: 24,
                    },
                )
                .await
                .unwrap();
            broker.shutdown().await;
            peer.await.unwrap();
            server.close().await;
        }
    })
    .await
    .unwrap();
}
