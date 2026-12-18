use super::*;
use crate::{KeyAction, KeyInput, PhysicalKey};
use std::time::Duration;

fn peer() -> EndpointId {
    crate::SecretKey::from_bytes(&[43; 32]).public()
}
fn launch() -> Launch {
    Launch {
        command: Command::new("/bin/cat"),
        options: {
            let mut options: SessionOptions = SessionOptions::default();
            options.shell_integration = false;
            options
        },
        history: None,
    }
}
async fn attach(host: &Host, connection: Uuid) -> SessionId {
    let Response::Sessions(sessions) = host
        .call(connection, peer(), Access::ALL, Request::List)
        .await
        .unwrap()
    else {
        panic!("session list")
    };
    let session = sessions[0];
    host.call(connection, peer(), Access::ALL, Request::Attach { session })
        .await
        .unwrap();
    host.call(connection, peer(), Access::ALL, Request::Claim)
        .await
        .unwrap();
    session
}
fn receipt(response: Response) -> InputReceipt {
    let Response::Input(InputStatus::Accepted { receipt, .. }) = response else {
        panic!("accepted receipt")
    };
    receipt
}

#[tokio::test]
async fn durable_input_ids_admit_once_and_keep_checkpoint_recovery() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("delivery.redb");
        let store = Store::open(&path, Default::default()).unwrap();
        let host = Host::with_delivery(vec![launch()], false, store.clone()).unwrap();
        let connection = Uuid::new_v4();
        let session = attach(&host, connection).await;
        assert_eq!(host.writer(session).await.unwrap(), Some(connection));
        let id = Uuid::new_v4();
        let input = Request::Input { id, bytes: b"private-input-canary-19d550\r".to_vec() };
        let first = receipt(host.call(connection, peer(), Access::ALL, input.clone()).await.unwrap());
        let duplicate = receipt(host.call(connection, peer(), Access::ALL, input).await.unwrap());
        assert_eq!(first, duplicate);
        let key_id = Uuid::new_v4();
        let key = Request::Key { id: key_id, event: KeyInput {
            action: KeyAction::Press, physical_key: PhysicalKey::Enter,
            modifiers: 0, consumed_modifiers: 0, unshifted_codepoint: None,
            text: String::new(), composing: false,
        }};
        let next = receipt(host.call(connection, peer(), Access::ALL, key.clone()).await.unwrap());
        let repeated = receipt(host.call(connection, peer(), Access::ALL, key).await.unwrap());
        assert_eq!(next.start, first.end);
        assert_eq!(next, repeated);
        assert!(matches!(host.call(connection, peer(), Access::ALL, Request::Input { id: key_id, bytes: vec![13] }).await, Err(Error::Invalid(_))));
        let mut typed_receipts = Vec::new();
        for request in [
            Request::Paste {
                id: Uuid::new_v4(), bytes: b"private-paste-canary-19d550".to_vec(),
                approved: true, bracketed: false,
            },
            Request::Mouse {
                id: Uuid::new_v4(),
                event: terminal_engine::MouseInput {
                    action: "press".into(), button: "left".into(), column: 0, row: 0,
                    column_fraction: 0.5, row_fraction: 0.5, modifiers: 0,
                },
            },
            Request::Focus { id: Uuid::new_v4(), focused: true },
        ] {
            let typed_id = request.input_id().unwrap();
            let admitted = receipt(host.call(connection, peer(), Access::ALL, request.clone()).await.unwrap());
            assert_eq!(receipt(host.call(connection, peer(), Access::ALL, request).await.unwrap()), admitted);
            typed_receipts.push((typed_id, admitted));
        }
        let Response::Checkpoint(bytes) = host.call(connection, peer(), Access::ALL, Request::Checkpoint).await.unwrap() else { panic!("checkpoint") };
        host.call(connection, peer(), Access::ALL, Request::Receipt { id }).await.unwrap();
        host.call(connection, peer(), Access::ALL, Request::Release).await.unwrap();
        assert_eq!(host.writer(session).await.unwrap(), None);
        drop(host);
        store.flush().unwrap();
        let evidence = store.get(peer(), id).unwrap().unwrap();
        let recovery = evidence.recovery.unwrap();
        assert_eq!(recovery.cursor.session, session);
        assert_eq!(recovery.checkpoint.unwrap().id.0, *blake3::hash(&bytes).as_bytes());
        assert!(matches!(evidence.state, State::Accepted { receipt, .. } if receipt == first));
        drop(store);
        let reopened = Store::open(&path, Default::default()).unwrap();
        assert!(matches!(reopened.get(peer(), key_id).unwrap().unwrap().state, State::Accepted { receipt, .. } if receipt == next));
        for (id, expected) in typed_receipts {
            assert!(matches!(
                reopened.get(peer(), id).unwrap().unwrap().state,
                State::Accepted { receipt, .. } if receipt == expected
            ));
        }
        // Neither key text, literal bytes, nor echoed output may enter this metadata store.
        let disk = std::fs::read(&path).unwrap();
        assert!(!disk.windows(b"private-input-canary-19d550".len()).any(|window| window == b"private-input-canary-19d550"));
        assert!(!disk.windows(b"private-paste-canary-19d550".len()).any(|window| window == b"private-paste-canary-19d550"));
    }).await.expect("delivery owner deadline");
}

#[tokio::test]
async fn restart_rejects_old_uuid_without_admitting_it_to_the_new_pty() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("delivery.redb"), Default::default()).unwrap();
        let connection = Uuid::new_v4();
        let first_host = Host::with_delivery(vec![launch()], false, store.clone()).unwrap();
        let first_session = attach(&first_host, connection).await;
        let id = Uuid::new_v4();
        let input = Request::Input {
            id,
            bytes: b"once\r".to_vec(),
        };
        let first = receipt(
            first_host
                .call(connection, peer(), Access::ALL, input.clone())
                .await
                .unwrap(),
        );
        drop(first_host);
        store.flush().unwrap();
        let prior = store.get(peer(), id).unwrap().unwrap();
        assert_eq!(prior.session, first_session);
        let second_host = Host::with_delivery(vec![launch()], false, store.clone()).unwrap();
        let second_session = attach(&second_host, connection).await;
        assert_ne!(first_session, second_session);
        assert!(matches!(
            second_host
                .call(connection, peer(), Access::ALL, input)
                .await,
            Err(Error::Uncertain(_))
        ));
        let next = receipt(
            second_host
                .call(
                    connection,
                    peer(),
                    Access::ALL,
                    Request::Input {
                        id: Uuid::new_v4(),
                        bytes: b"fresh\r".to_vec(),
                    },
                )
                .await
                .unwrap(),
        );
        assert_eq!(next.start, 0, "old UUID must never reach the new PTY");
        assert_eq!(store.get(peer(), id).unwrap().unwrap(), prior);
        assert_eq!(first.start, 0);
    })
    .await
    .expect("restart delivery deadline");
}

#[test]
fn revoked_writer_reservation_never_dispatches_and_does_not_poison_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path().join("delivery.redb"),
        crate::delivery::Options {
            max_records: NonZeroUsize::new(1).unwrap(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut owner = HostOwner::new(
        Scheduler::default(),
        Arc::new(Mutex::new(Vec::new())),
        watch::channel(()).0,
        None,
    );
    let session = owner
        .scheduler
        .insert(terminal_engine::Session::replay(Default::default()).unwrap())
        .unwrap();
    owner
        .attachments
        .insert(session, Rc::new(RefCell::new(Journal::default())));
    owner.generations.insert(session, Uuid::new_v4());
    let (wake, notified) = mpsc::channel();
    owner
        .enable_delivery(
            store.clone(),
            OwnerWake::External(Arc::new(move || {
                let _ = wake.send(());
            })),
        )
        .unwrap();
    let connection = Uuid::new_v4();
    let make_call = |request| {
        let (reply, receive) = oneshot::channel();
        (
            Call {
                connection,
                peer: peer(),
                access: Access::ALL,
                request: HostRequest::Remote(request),
                expected: None,
                reply,
            },
            receive,
        )
    };
    for request in [Request::Attach { session }, Request::Claim] {
        let (mut call, _receive) = make_call(request);
        owner.dispatch(&mut call).unwrap();
    }
    let id = Uuid::new_v4();
    let (call, mut receive) = make_call(Request::Input {
        id,
        bytes: b"must-not-send".to_vec(),
    });
    owner.request(call);
    // Change the lease while the worker owns the reservation, before owner dispatch.
    for request in [Request::Release, Request::Claim] {
        let (mut call, _receive) = make_call(request);
        owner.dispatch(&mut call).unwrap();
    }
    notified.recv_timeout(Duration::from_secs(1)).unwrap();
    owner.drain_delivery();
    assert!(matches!(
        receive.try_recv().unwrap(),
        Err(Error::Invalid(_))
    ));
    assert!(
        owner.ledger.is_empty(),
        "stale lease must never reach input admission"
    );
    store.flush().unwrap();
    assert!(
        store.get(peer(), id).unwrap().is_none(),
        "cancelled reservation must not fill retention"
    );
}

#[test]
fn tiny_ledger_keeps_pending_evidence_until_its_final_update_is_queued() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path().join("delivery.redb"),
        crate::delivery::Options {
            max_records: NonZeroUsize::new(2).unwrap(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut owner = HostOwner::new(
        Scheduler::default(),
        Arc::new(Mutex::new(Vec::new())),
        watch::channel(()).0,
        None,
    );
    owner.ledger = LruCache::new(NonZeroUsize::new(1).unwrap());
    let (wake, notified) = mpsc::channel();
    owner
        .enable_delivery(
            store.clone(),
            OwnerWake::External(Arc::new(move || {
                let _ = wake.send(());
            })),
        )
        .unwrap();
    let session = serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap();
    let generation = Uuid::new_v4();
    owner.generations.insert(session, generation);
    for _ in 0..3 {
        let id = Uuid::new_v4();
        let record = Record {
            evidence: Evidence {
                peer: peer(),
                id,
                session,
                process_generation: owner.delivery.as_ref().unwrap().process,
                share_generation: generation,
                created_at_millis: crate::delivery::now_millis(),
                state: State::Pending,
                recovery: None,
            },
            fingerprint: [9; 32],
        };
        let reservation = store.pin(peer(), id);
        store.reserve(&record).unwrap();
        owner.ledger.put(
            (peer(), session, id),
            InputRecord {
                fingerprint: blake3::Hash::from(record.fingerprint),
                result: Err("admission outcome is unavailable".into()),
                durable: Some(record),
            },
        );
        owner
            .delivery
            .as_mut()
            .unwrap()
            .pending
            .insert((peer(), session, id), reservation);
        assert!(matches!(owner.make_input_room(), Err(Error::Busy)));
        assert!(owner.ledger.contains(&(peer(), session, id)));
        owner.persist_deliveries();
        owner.make_input_room().unwrap();
        assert!(owner.ledger.is_empty());
        store.flush().unwrap();
        assert_eq!(
            store.get(peer(), id).unwrap().unwrap().state,
            State::Uncertain
        );
        notified.recv_timeout(Duration::from_secs(1)).unwrap();
        owner.drain_delivery();
        owner.persist_deliveries();
        assert_eq!(owner.delivery.as_ref().unwrap().in_flight, 0);
    }
}

#[test]
fn fingerprints_are_owner_local_and_identifier_scoped() {
    let make_owner = || {
        HostOwner::new(
            Scheduler::default(),
            Arc::new(Mutex::new(Vec::new())),
            watch::channel(()).0,
            None,
        )
    };
    let first = make_owner();
    let second = make_owner();
    let request = Request::Input {
        id: Uuid::new_v4(),
        bytes: vec![13],
    };
    let same_input = Request::Input {
        id: Uuid::new_v4(),
        bytes: vec![13],
    };
    let fingerprint = first.input_fingerprint(&request).unwrap().1;
    assert_ne!(fingerprint, first.input_fingerprint(&same_input).unwrap().1);
    assert_ne!(fingerprint, second.input_fingerprint(&request).unwrap().1);
}
