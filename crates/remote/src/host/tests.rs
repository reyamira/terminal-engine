use super::*;
use terminal_engine::Session;

fn peer(byte: u8) -> EndpointId {
    crate::SecretKey::from_bytes(&[byte; 32]).public()
}

fn owner() -> (HostOwner, SessionId, SessionId) {
    let mut scheduler = Scheduler::default();
    let first = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let second = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let mut attachments = AttachmentRegistry::new(NonZeroUsize::new(1).unwrap());
    attachments.insert(first, Rc::new(RefCell::new(Journal::default())));
    attachments.insert(second, Rc::new(RefCell::new(Journal::default())));
    let (changed, _) = watch::channel(());
    (
        HostOwner {
            scheduler,
            attachments,
            connections: HashMap::new(),
            cells: HashMap::from([(first, (10, 20)), (second, (10, 20))]),
            ledger: LruCache::new(NonZeroUsize::new(MAX_LEDGER).unwrap()),
            fingerprint_key: [0; 32],
            artifacts: artifacts::Store::default(),
            recordings: HashMap::new(),
            controls: Arc::new(Mutex::new(Vec::new())),
            changed,
        },
        first,
        second,
    )
}

fn dispatch(
    owner: &mut HostOwner,
    connection: Uuid,
    request: Request,
    expected: Option<Attachment>,
) -> Result<Reply> {
    let (reply, _receive) = oneshot::channel();
    owner.dispatch(&mut Call {
        connection,
        peer: peer(1),
        access: Access::ALL,
        request,
        expected,
        reply,
    })
}

#[test]
fn switching_revokes_writer_and_invalidates_old_watch() {
    let (mut host, first, second) = owner();
    let connection = Uuid::new_v4();
    dispatch(
        &mut host,
        connection,
        Request::Attach { session: first },
        None,
    )
    .unwrap();
    dispatch(&mut host, connection, Request::Claim, None).unwrap();
    let Reply::Pending(handle) = dispatch(
        &mut host,
        connection,
        Request::Watch {
            since: Cursor {
                session: first,
                sequence: 0,
            },
        },
        None,
    )
    .unwrap() else {
        panic!("watch must wait");
    };
    dispatch(
        &mut host,
        connection,
        Request::Attach { session: second },
        None,
    )
    .unwrap();
    assert!(host.attachments.writer(first).is_none());
    assert!(host.connections[&connection].writer.is_none());
    assert!(
        dispatch(
            &mut host,
            connection,
            Request::Resize {
                columns: 20,
                rows: 10
            },
            None
        )
        .is_err()
    );
    dispatch(
        &mut host,
        connection,
        Request::Attach { session: first },
        None,
    )
    .unwrap();
    assert!(
        dispatch(
            &mut host,
            connection,
            Request::Watch {
                since: Cursor {
                    session: first,
                    sequence: 0
                }
            },
            Some(handle)
        )
        .is_err()
    );
}

#[test]
fn failed_claim_does_not_create_or_release_phantom_ownership() {
    let (mut host, session, _) = owner();
    let writer = Uuid::new_v4();
    let reader = Uuid::new_v4();
    for connection in [writer, reader] {
        dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
    }
    dispatch(&mut host, writer, Request::Claim, None).unwrap();
    let lease = host.attachments.writer(session);
    assert!(dispatch(&mut host, reader, Request::Claim, None).is_err());
    assert!(host.connections[&reader].writer.is_none());
    dispatch(&mut host, reader, Request::Release, None).unwrap();
    assert_eq!(host.attachments.writer(session), lease);
    assert!(
        dispatch(
            &mut host,
            reader,
            Request::Resize {
                columns: 20,
                rows: 10
            },
            None
        )
        .is_err()
    );
}

#[test]
fn receipt_expiry_is_unknown_and_does_not_permanently_block_input() {
    let (mut host, session, _) = owner();
    let connection = Uuid::new_v4();
    dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
    dispatch(&mut host, connection, Request::Claim, None).unwrap();
    let original = Uuid::new_v4();
    host.ledger = LruCache::new(NonZeroUsize::new(1).unwrap());
    host.ledger.put(
        (peer(1), session, original),
        InputRecord {
            fingerprint: blake3::keyed_hash(&host.fingerprint_key, &[]),
            result: Err("previous failed admission".into()),
        },
    );
    assert!(matches!(
        dispatch(
            &mut host,
            connection,
            Request::Input {
                id: Uuid::new_v4(),
                bytes: vec![1]
            },
            None
        ),
        Err(Error::Uncertain(_))
    ));
    assert!(matches!(
        dispatch(
            &mut host,
            connection,
            Request::Receipt { id: original },
            None
        )
        .unwrap(),
        Reply::Response(Response::Input(InputStatus::Unknown))
    ));
}

#[test]
fn read_only_cannot_claim_and_receipts_are_peer_scoped() {
    let (mut host, session, _) = owner();
    let connection = Uuid::new_v4();
    dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
    let (reply, _receive) = oneshot::channel();
    assert!(matches!(
        host.dispatch(&mut Call {
            connection,
            peer: peer(1),
            access: Access::READ_ONLY,
            request: Request::Claim,
            expected: None,
            reply
        }),
        Err(Error::Denied)
    ));
    assert!(host.attachments.writer(session).is_none());
    let id = Uuid::new_v4();
    host.ledger.put(
        (peer(2), session, id),
        InputRecord {
            fingerprint: blake3::keyed_hash(&host.fingerprint_key, &[1]),
            result: Err("private outcome".into()),
        },
    );
    assert!(matches!(
        dispatch(&mut host, connection, Request::Receipt { id }, None).unwrap(),
        Reply::Response(Response::Input(InputStatus::Unknown))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn reconnect_receipt_lookup_and_duplicate_input_never_resend() {
    let host = Host::new(vec![Launch {
        command: Command::new("/bin/cat"),
        options: SessionOptions {
            shell_integration: false,
            ..SessionOptions::default()
        },
        history: None,
    }])
    .unwrap();
    let connection = Uuid::new_v4();
    let remote = peer(1);
    let Response::Sessions(sessions) = host
        .call(connection, remote, Access::ALL, Request::List)
        .await
        .unwrap()
    else {
        panic!("sessions");
    };
    let session = sessions[0];
    host.call(connection, remote, Access::ALL, Request::Attach { session })
        .await
        .unwrap();
    host.call(connection, remote, Access::ALL, Request::Claim)
        .await
        .unwrap();
    let id = Uuid::new_v4();
    let bytes = b"one".to_vec();
    let Response::Input(InputStatus::Accepted { receipt: first, .. }) = host
        .call(
            connection,
            remote,
            Access::ALL,
            Request::Input {
                id,
                bytes: bytes.clone(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("receipt");
    };
    host.disconnect(connection).await;
    let connection = Uuid::new_v4();
    host.call(connection, remote, Access::ALL, Request::Attach { session })
        .await
        .unwrap();
    let Response::Input(InputStatus::Accepted { receipt: found, .. }) = host
        .call(connection, remote, Access::ALL, Request::Receipt { id })
        .await
        .unwrap()
    else {
        panic!("receipt after reconnect");
    };
    assert_eq!(first, found);
    let Response::Input(InputStatus::Accepted {
        receipt: duplicate, ..
    }) = host
        .call(
            connection,
            remote,
            Access::ALL,
            Request::Input { id, bytes },
        )
        .await
        .unwrap()
    else {
        panic!("deduplicated receipt without a new writer claim");
    };
    assert_eq!(first, duplicate);
    assert!(
        host.call(
            connection,
            remote,
            Access::ALL,
            Request::Input {
                id,
                bytes: b"changed".to_vec()
            }
        )
        .await
        .is_err()
    );
    assert!(
        host.call(
            connection,
            remote,
            Access::ALL,
            Request::Input {
                id: Uuid::new_v4(),
                bytes: b"two".to_vec()
            }
        )
        .await
        .is_err()
    );
    host.call(connection, remote, Access::ALL, Request::Claim)
        .await
        .unwrap();
    let Response::Input(InputStatus::Accepted { receipt: next, .. }) = host
        .call(
            connection,
            remote,
            Access::ALL,
            Request::Input {
                id: Uuid::new_v4(),
                bytes: b"two".to_vec(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("new input receipt");
    };
    assert_eq!(next.start, first.end);
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_watch_drops_its_only_subscription() {
    let host = Host::new(vec![Launch {
        command: Command::new("/bin/cat"),
        options: SessionOptions {
            shell_integration: false,
            ..SessionOptions::default()
        },
        history: None,
    }])
    .unwrap();
    let connection = Uuid::new_v4();
    let remote = peer(1);
    let Response::Sessions(sessions) = host
        .call(connection, remote, Access::ALL, Request::List)
        .await
        .unwrap()
    else {
        panic!("sessions");
    };
    let session = sessions[0];
    host.call(connection, remote, Access::ALL, Request::Attach { session })
        .await
        .unwrap();
    {
        let watch = host.call(
            connection,
            remote,
            Access::ALL,
            Request::Watch {
                since: Cursor {
                    session,
                    sequence: 0,
                },
            },
        );
        tokio::pin!(watch);
        assert!(futures_util::poll!(watch.as_mut()).is_pending());
        assert_eq!(host.changed.receiver_count(), 1);
    }
    assert_eq!(host.changed.receiver_count(), 0);
    host.disconnect(connection).await;
}

#[test]
fn visible_updates_drop_history_metadata_and_inactive_screen() {
    let (mut host, session, _) = owner();
    host.scheduler
        .with_session(session, |source| {
            source
                .feed(b"\x1b]2;private-title\x07\x1b]7;file:///private/path\x07private-primary\r\n")
                .unwrap();
            for _ in 0..40 {
                source.feed(b"private-history\r\n").unwrap();
            }
            source
                .feed(b"\x1b[?1049h\x1b[2J\x1b[Hpublic-visible")
                .unwrap();
        })
        .unwrap();
    let update = host.visible_sync(session).unwrap();
    let Change::Full(bytes) = update.change else {
        panic!("view must never send raw deltas")
    };
    let recovered =
        persistence::RecoveredSnapshot::decode(&bytes, None, &persistence::Limits::default())
            .unwrap();
    assert_eq!(recovered.metadata().source_session_id, session);
    assert!(recovered.metadata().title.is_empty());
    assert!(recovered.metadata().cwd.is_none());
    let mut visible = recovered.restore(SessionOptions::default()).unwrap();
    let screen = visible.view().unwrap().read("screen", "plain").unwrap();
    assert!(screen.contains("public-visible"));
    assert!(!screen.contains("private"));
    assert!(
        visible
            .view()
            .unwrap()
            .read("history", "plain")
            .unwrap()
            .is_empty()
    );
    visible.feed(b"\x1b[?1049l").unwrap();
    assert!(
        !visible
            .view()
            .unwrap()
            .read("screen", "plain")
            .unwrap()
            .contains("private")
    );
    let connection = Uuid::new_v4();
    dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
    assert!(matches!(
        dispatch(
            &mut host,
            connection,
            Request::ViewWatch {
                since: Cursor {
                    session,
                    sequence: 0
                }
            },
            None
        )
        .unwrap(),
        Reply::Pending(_)
    ));
    let Reply::Response(Response::Update(update)) = dispatch(
        &mut host,
        connection,
        Request::View {
            since: Some(Cursor {
                session,
                sequence: 0,
            }),
        },
        None,
    )
    .unwrap() else {
        panic!("view response")
    };
    assert!(matches!(update.change, Change::Full(_)));
}

#[test]
fn immutable_exports_require_history_on_every_range_and_stay_session_scoped() {
    let (mut host, session, other) = owner();
    let connection = Uuid::new_v4();
    dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
    let Reply::Response(Response::Export(manifest)) = dispatch(
        &mut host,
        connection,
        Request::Export {
            kind: crate::artifact::Kind::Checkpoint,
        },
        None,
    )
    .unwrap() else {
        panic!("export manifest")
    };
    let range = host.artifacts.range(session, manifest.id, 0).unwrap();
    manifest.verify_range(&range).unwrap();
    assert!(host.artifacts.range(other, manifest.id, 0).is_err());
    let (reply, _) = oneshot::channel();
    assert!(matches!(
        host.dispatch(&mut Call {
            connection,
            peer: peer(1),
            access: Access::READ_ONLY,
            request: Request::Artifact {
                id: manifest.id,
                offset: 0
            },
            expected: None,
            reply,
        }),
        Err(Error::Denied)
    ));
    let reconnected = Uuid::new_v4();
    dispatch(&mut host, reconnected, Request::Attach { session }, None).unwrap();
    assert!(matches!(
        dispatch(
            &mut host,
            reconnected,
            Request::Artifact {
                id: manifest.id,
                offset: 0
            },
            None
        )
        .unwrap(),
        Reply::Response(Response::Artifact(_))
    ));
}

#[test]
fn recording_export_seals_real_output_without_input_capture() {
    let (mut host, session, _) = owner();
    host.scheduler
        .with_session(session, |source| {
            source
                .start_recording_with_limits(
                    terminal_engine::recording::Options::default(),
                    terminal_engine::recording::RetentionLimits {
                        max_events: 100,
                        max_heap_bytes: 1024 * 1024,
                    },
                )
                .unwrap();
            source.feed(b"recorded-output").unwrap();
        })
        .unwrap();
    let manifest = host
        .export(session, crate::artifact::Kind::Recording)
        .unwrap();
    let mut bytes = Vec::new();
    for offset in (0..manifest.size).step_by(crate::CHUNK) {
        bytes.extend(
            host.artifacts
                .range(session, manifest.id, offset)
                .unwrap()
                .bytes,
        );
    }
    manifest.verify(&bytes).unwrap();
    let recording = terminal_engine::recording::Recording::from_json(&bytes).unwrap();
    assert!(recording.events().iter().any(|event| matches!(
        &event.kind, terminal_engine::recording::Event::Output { bytes } if bytes == b"recorded-output"
    )));
    assert!(
        !recording
            .events()
            .iter()
            .any(|event| matches!(event.kind, terminal_engine::recording::Event::Input { .. }))
    );
    host.scheduler
        .with_session(session, |source| source.feed(b"later-output"))
        .unwrap()
        .1
        .unwrap();
    assert_eq!(
        host.export(session, crate::artifact::Kind::Recording)
            .unwrap(),
        manifest
    );
}
