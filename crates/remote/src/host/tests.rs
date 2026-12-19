use super::*;
use terminal_engine::Session;

mod collaboration;
mod semantic;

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
    (
        HostOwner {
            scheduler,
            attachments,
            connections: HashMap::new(),
            collaboration: HashMap::new(),
            ledger: LruCache::new(NonZeroUsize::new(MAX_LEDGER).unwrap()),
            fingerprint_key: [0; 32],
            artifacts: artifacts::Worker::default(),
            recordings: HashSet::new(),
            controls: Arc::new(Mutex::new(Vec::new())),
            membership: watch::channel(()).0,
            subscriptions: HashMap::new(),
            recording_exports: None,
            #[cfg(feature = "delivery-store")]
            delivery: None,
            #[cfg(feature = "delivery-store")]
            generations: HashMap::new(),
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
        request: HostRequest::Remote(request),
        expected,
        reply,
    })
}

fn finish_reply(host: &mut HostOwner, connection: Uuid, reply: Reply) -> Result<Response> {
    match reply {
        Reply::Response(response) => Ok(response),
        Reply::Artifact(handle, receive) => {
            let result = receive.blocking_recv().unwrap();
            let (reply, _) = oneshot::channel();
            host.dispatch(&mut Call {
                connection,
                peer: peer(1),
                access: Access::ALL,
                request: HostRequest::ValidateArtifact(handle),
                expected: None,
                reply,
            })?;
            result
        }
        Reply::Pending(..) => panic!("request cannot wait for screen changes"),
        Reply::Writer(..) => panic!("remote request cannot inspect writers"),
        Reply::Images(..) => panic!("remote request cannot request image resources"),
    }
}

fn respond(host: &mut HostOwner, connection: Uuid, request: Request) -> Result<Response> {
    let reply = dispatch(host, connection, request, None)?;
    finish_reply(host, connection, reply)
}

fn artifact_range(
    host: &HostOwner,
    session: SessionId,
    id: crate::artifact::Id,
    offset: u64,
) -> Result<crate::artifact::Range> {
    match host
        .artifacts
        .range(session, id, offset, true)?
        .blocking_recv()
        .unwrap()?
    {
        Response::Artifact(range) => Ok(range),
        _ => panic!("artifact range response"),
    }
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
    let Reply::Pending(handle, mut changed) = dispatch(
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
    assert!(changed.has_changed().unwrap());
    changed.borrow_and_update();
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
            #[cfg(feature = "delivery-store")]
            durable: None,
        },
    );
    let rejected = Uuid::new_v4();
    assert!(matches!(
        dispatch(
            &mut host,
            connection,
            Request::Input {
                id: rejected,
                bytes: vec![1]
            },
            None
        ),
        Err(Error::Engine(error)) if error.kind() == terminal_engine::ErrorKind::Unsupported
    ));
    assert!(matches!(
        dispatch(&mut host, connection, Request::Receipt { id: rejected }, None),
        Err(Error::Engine(error)) if error.kind() == terminal_engine::ErrorKind::Unsupported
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
            request: HostRequest::Remote(Request::Claim),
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
            #[cfg(feature = "delivery-store")]
            durable: None,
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
        options: {
            let mut options = SessionOptions::default();
            options.shell_integration = false;
            options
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

#[test]
fn watches_receive_only_their_sessions_changes_and_revocations() {
    let (mut host, first, second) = owner();
    let first_connection = Uuid::new_v4();
    let second_connection = Uuid::new_v4();
    let mut subscribe = |connection, session| {
        dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
        let Reply::Pending(_, changed) = dispatch(
            &mut host,
            connection,
            Request::Watch {
                since: Cursor {
                    session,
                    sequence: 0,
                },
            },
            None,
        )
        .unwrap() else {
            panic!("watch must wait");
        };
        changed
    };
    let mut first_changed = subscribe(first_connection, first);
    let mut second_changed = subscribe(second_connection, second);
    host.attachments
        .state(first)
        .unwrap()
        .borrow_mut()
        .event(stream::Event {
            sequence: 1,
            at: Instant::now(),
            data: stream::Data::Output(b"first"),
        });
    // Publication can precede delivery of the Pending reply to the caller.
    host.publish_changes();
    assert!(first_changed.has_changed().unwrap());
    assert!(!second_changed.has_changed().unwrap());
    first_changed.borrow_and_update();

    dispatch(
        &mut host,
        first_connection,
        Request::Attach { session: second },
        None,
    )
    .unwrap();
    assert!(first_changed.has_changed().unwrap());
    assert!(!second_changed.has_changed().unwrap());
    first_changed.borrow_and_update();

    let (reply, mut receive) = oneshot::channel();
    host.controls.lock().unwrap().push(Disconnect {
        connection: second_connection,
        reply,
    });
    host.drain_controls();
    receive.try_recv().unwrap();
    assert!(!first_changed.has_changed().unwrap());
    assert!(second_changed.has_changed().unwrap());
    second_changed.borrow_and_update();

    assert!(host.unshare(first));
    assert!(first_changed.has_changed().is_err());
    assert!(!second_changed.has_changed().unwrap());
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
    let screen = visible.view().unwrap().screen_text().unwrap();
    assert!(screen.contains("public-visible"));
    assert!(!screen.contains("private"));
    assert!(
        visible
            .view()
            .unwrap()
            .read(
                terminal_engine::ReadScope::History,
                terminal_engine::ReadFormat::Plain
            )
            .unwrap()
            .is_empty()
    );
    visible.feed(b"\x1b[?1049l").unwrap();
    assert!(
        !visible
            .view()
            .unwrap()
            .screen_text()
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
                    sequence: journal::PROJECTED_SEQUENCE
                }
            },
            None
        )
        .unwrap(),
        Reply::Pending(..)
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
    assert_eq!(update.cursor.sequence, journal::PROJECTED_SEQUENCE);
    let Response::Update(normal) = respond(
        &mut host,
        connection,
        Request::Watch {
            since: update.cursor,
        },
    )
    .unwrap() else {
        panic!("normal watch response")
    };
    assert!(matches!(normal.change, Change::Full(_)));
    let Reply::Response(Response::Update(projected)) = dispatch(
        &mut host,
        connection,
        Request::ViewWatch {
            since: normal.cursor,
        },
        None,
    )
    .unwrap() else {
        panic!("projected watch must not accept a normal cursor")
    };
    assert_eq!(projected.cursor.sequence, journal::PROJECTED_SEQUENCE);
}

#[test]
fn immutable_exports_require_history_on_every_range_and_stay_session_scoped() {
    let (mut host, session, other) = owner();
    let connection = Uuid::new_v4();
    dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
    let Response::Export(manifest) = respond(
        &mut host,
        connection,
        Request::Export {
            kind: crate::artifact::Kind::Checkpoint,
        },
    )
    .unwrap() else {
        panic!("export manifest")
    };
    let range = artifact_range(&host, session, manifest.id, 0).unwrap();
    manifest.verify_range(&range).unwrap();
    assert!(artifact_range(&host, other, manifest.id, 0).is_err());
    let (reply, _) = oneshot::channel();
    assert!(matches!(
        host.dispatch(&mut Call {
            connection,
            peer: peer(1),
            access: Access::READ_ONLY,
            request: HostRequest::Remote(Request::Artifact {
                id: manifest.id,
                offset: 0
            }),
            expected: None,
            reply,
        }),
        Err(Error::Denied)
    ));
    let reconnected = Uuid::new_v4();
    dispatch(&mut host, reconnected, Request::Attach { session }, None).unwrap();
    assert!(matches!(
        respond(
            &mut host,
            reconnected,
            Request::Artifact {
                id: manifest.id,
                offset: 0
            },
        )
        .unwrap(),
        Response::Artifact(_)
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
                    terminal_engine::recording::RetentionLimits::new(100, 1024 * 1024),
                )
                .unwrap();
            source.feed(b"recorded-output").unwrap();
        })
        .unwrap();
    let connection = Uuid::new_v4();
    dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
    let Response::Export(manifest) = respond(
        &mut host,
        connection,
        Request::Export {
            kind: crate::artifact::Kind::Recording,
        },
    )
    .unwrap() else {
        panic!("recording manifest")
    };
    let mut bytes = Vec::new();
    for offset in (0..manifest.size).step_by(crate::CHUNK) {
        bytes.extend(
            artifact_range(&host, session, manifest.id, offset)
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
    let Response::Export(repeated) = respond(
        &mut host,
        connection,
        Request::Export {
            kind: crate::artifact::Kind::Recording,
        },
    )
    .unwrap() else {
        panic!("sealed recording manifest")
    };
    assert_eq!(repeated, manifest);
}

#[test]
fn busy_artifact_worker_preserves_capture_and_revokes_in_flight_results() {
    let (mut host, session, other) = owner();
    let connection = Uuid::new_v4();
    dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
    host.scheduler
        .with_session(session, |source| {
            source.start_recording(terminal_engine::recording::Options::default())
        })
        .unwrap()
        .1
        .unwrap();
    let release = host.artifacts.pause();
    let permits: Vec<_> = (0..4).map(|_| host.artifacts.reserve().unwrap()).collect();
    assert!(matches!(
        dispatch(
            &mut host,
            connection,
            Request::Export {
                kind: crate::artifact::Kind::Recording
            },
            None,
        ),
        Err(Error::Busy)
    ));
    host.scheduler
        .with_session(session, |source| source.feed(b"after-busy"))
        .unwrap()
        .1
        .unwrap();
    drop(permits);
    let pending = dispatch(
        &mut host,
        connection,
        Request::Export {
            kind: crate::artifact::Kind::Recording,
        },
        None,
    )
    .unwrap();
    // Neither native requests nor attachment revocation wait for artifact I/O.
    assert!(matches!(
        dispatch(&mut host, connection, Request::List, None).unwrap(),
        Reply::Response(Response::Sessions(_))
    ));
    dispatch(
        &mut host,
        connection,
        Request::Attach { session: other },
        None,
    )
    .unwrap();
    release.send(()).unwrap();
    assert!(finish_reply(&mut host, connection, pending).is_err());
    dispatch(&mut host, connection, Request::Attach { session }, None).unwrap();
    let Response::Export(manifest) = respond(
        &mut host,
        connection,
        Request::Export {
            kind: crate::artifact::Kind::Recording,
        },
    )
    .unwrap() else {
        panic!("recording retry")
    };
    let mut bytes = Vec::new();
    for offset in (0..manifest.size).step_by(crate::CHUNK) {
        bytes.extend(
            artifact_range(&host, session, manifest.id, offset)
                .unwrap()
                .bytes,
        );
    }
    manifest.verify(&bytes).unwrap();
    let recording = terminal_engine::recording::Recording::from_json(&bytes).unwrap();
    assert!(recording.events().iter().any(|event| matches!(
        &event.kind,
        terminal_engine::recording::Event::Output { bytes } if bytes == b"after-busy"
    )));
}

#[test]
fn semantic_snapshot_uses_host_evidence_and_requires_history_permission() {
    let (mut host, session, _) = owner();
    let connection = Uuid::new_v4();
    respond(&mut host, connection, Request::Attach { session }).unwrap();
    host.scheduler
        .with_session(session, |source| {
            source
                .feed(
                    concat!(
                        "\x1b]3008;start=remote;type=remote;targethost=server\x07",
                        "\x1b]133;C\x07\x1b]9;4;1;40\x07\x1b[?1049h",
                    )
                    .as_bytes(),
                )
                .unwrap();
        })
        .unwrap();
    let expected = host
        .scheduler
        .session(session)
        .unwrap()
        .activity_intelligence();
    let expected_command = host
        .scheduler
        .session(session)
        .unwrap()
        .active_command()
        .unwrap()
        .id
        .0;
    let Response::Semantic {
        session: actual,
        intelligence,
        active_command_id,
        commands,
    } = respond(&mut host, connection, Request::Semantic).unwrap()
    else {
        panic!("semantic snapshot")
    };
    assert_eq!(actual, session);
    assert_eq!(intelligence, expected);
    assert!(intelligence.application.unwrap().alternate_screen);
    assert_eq!(
        intelligence
            .remote_context()
            .unwrap()
            .target_host
            .as_deref(),
        Some("server")
    );
    assert_eq!(active_command_id, Some(expected_command));
    assert!(commands.iter().any(|command| command.id == expected_command
        && command.start_observed
        && !command.completion_observed));
    let (reply, _) = oneshot::channel();
    assert!(matches!(
        host.dispatch(&mut Call {
            connection,
            peer: peer(1),
            access: Access::READ_ONLY,
            request: HostRequest::Remote(Request::Semantic),
            expected: None,
            reply,
        }),
        Err(Error::Denied)
    ));
}
