use super::*;
use std::process::Command;
use terminal_engine::Session;

struct Fixture {
    host: Host,
    embedded: EmbeddedHost,
    sessions: HashMap<SessionId, Session>,
    session: SessionId,
    connection: Uuid,
}

impl Fixture {
    fn new() -> Self {
        let mut source =
            Session::spawn_command(Default::default(), Command::new("/bin/cat")).unwrap();
        source.start_recording(Default::default()).unwrap();
        Self::with_source(source)
    }

    fn replay() -> Self {
        Self::with_source(Session::replay(Default::default()).unwrap())
    }

    fn with_source(source: Session) -> Self {
        let session = source.id();
        let mut sessions = HashMap::from([(session, source)]);
        let (host, mut embedded) = Host::embedded_with_waker(Arc::new(|| {}));
        embedded.share(&mut sessions, session).unwrap();
        let mut fixture = Self {
            host,
            embedded,
            sessions,
            session,
            connection: Uuid::new_v4(),
        };
        fixture.response(Request::Attach { session }).unwrap();
        fixture.response(Request::Claim).unwrap();
        fixture
    }

    fn accepted_bytes(&self) -> u64 {
        self.sessions[&self.session]
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes
    }

    fn enqueue(&self, request: HostRequest) -> oneshot::Receiver<Result<Reply>> {
        let (reply, receive) = oneshot::channel();
        assert!(
            self.host
                .owner
                .send(Call {
                    connection: self.connection,
                    peer: crate::SecretKey::from_bytes(&[7; 32]).public(),
                    access: Access::ALL,
                    request,
                    expected: None,
                    reply,
                })
                .is_ok()
        );
        receive
    }

    fn dispatch(&mut self, request: HostRequest) -> Result<Reply> {
        let mut receive = self.enqueue(request);
        self.embedded.pump(&mut self.sessions).unwrap();
        receive.try_recv().unwrap()
    }

    fn response(&mut self, request: Request) -> Result<Response> {
        match self.dispatch(HostRequest::Remote(request))? {
            Reply::Response(response) => Ok(response),
            _ => panic!("expected immediate response"),
        }
    }

    fn artifact(&mut self, request: Request) -> Result<Response> {
        let Reply::Artifact(guard, receive) = self.dispatch(HostRequest::Remote(request))? else {
            panic!("expected artifact work")
        };
        let result = receive.blocking_recv().unwrap();
        self.dispatch(HostRequest::ValidateArtifact(guard))?;
        result
    }
}

#[test]
fn reshare_forces_full_state_without_replaying_accepted_input() {
    let mut fixture = Fixture::new();
    let id = Uuid::new_v4();
    let input = || Request::Input {
        id,
        bytes: b"only-once".to_vec(),
    };
    assert!(matches!(
        fixture.response(input()).unwrap(),
        Response::Input(InputStatus::Accepted { .. })
    ));
    let Response::Update(before) = fixture.response(Request::Sync { since: None }).unwrap() else {
        panic!("initial state")
    };
    fixture.embedded.unshare(fixture.session);
    fixture
        .sessions
        .get_mut(&fixture.session)
        .unwrap()
        .resize(92, 33, 8, 16)
        .unwrap();
    fixture
        .embedded
        .share(&mut fixture.sessions, fixture.session)
        .unwrap();
    fixture
        .response(Request::Attach {
            session: fixture.session,
        })
        .unwrap();
    // Receipt evidence survives, even though the writer lease does not.
    assert!(matches!(
        fixture.response(input()).unwrap(),
        Response::Input(InputStatus::Accepted { .. })
    ));
    assert_eq!(fixture.accepted_bytes(), b"only-once".len() as u64);
    let Response::Update(after) = fixture
        .response(Request::Sync {
            since: Some(before.cursor),
        })
        .unwrap()
    else {
        panic!("replacement state")
    };
    assert!(after.cursor.sequence > before.cursor.sequence);
    assert!(matches!(after.change, Change::Full(_)));
    assert!(matches!(
        fixture
            .dispatch(HostRequest::Remote(Request::Watch {
                since: before.cursor
            }))
            .unwrap(),
        Reply::Response(Response::Update(_))
    ));
    assert!(
        fixture
            .response(Request::Input {
                id: Uuid::new_v4(),
                bytes: b"no-lease".to_vec()
            })
            .is_err()
    );
}

#[test]
fn interleaved_sessions_apply_contiguous_deltas_and_reshare_rejects_stale_cursors() {
    let mut fixture = Fixture::replay();
    let second = Session::replay(Default::default()).unwrap();
    let second_id = second.id();
    fixture.sessions.insert(second_id, second);
    fixture
        .embedded
        .share(&mut fixture.sessions, second_id)
        .unwrap();
    let Response::Update(first_base) = fixture.response(Request::Sync { since: None }).unwrap()
    else {
        panic!("first checkpoint");
    };
    let stale = first_base.cursor;
    let mut first_replica = crate::Replica::new();
    first_replica.apply(first_base).unwrap();
    fixture
        .response(Request::Attach { session: second_id })
        .unwrap();
    let Response::Update(second_base) = fixture.response(Request::Sync { since: None }).unwrap()
    else {
        panic!("second checkpoint");
    };
    let mut second_replica = crate::Replica::new();
    second_replica.apply(second_base).unwrap();

    for (id, bytes) in [
        (fixture.session, b"A1".as_slice()),
        (second_id, b"B1".as_slice()),
        (fixture.session, b"A2".as_slice()),
        (second_id, b"B2".as_slice()),
    ] {
        fixture.sessions.get_mut(&id).unwrap().feed(bytes).unwrap();
    }
    for (id, replica, text) in [
        (fixture.session, &mut first_replica, "A1A2"),
        (second_id, &mut second_replica, "B1B2"),
    ] {
        fixture.response(Request::Attach { session: id }).unwrap();
        let Response::Update(update) = fixture
            .response(Request::Sync {
                since: replica.cursor(),
            })
            .unwrap()
        else {
            panic!("incremental update");
        };
        assert!(matches!(&update.change, Change::Delta(events) if events.len() == 2));
        replica.apply(update).unwrap();
        assert!(
            replica
                .session()
                .unwrap()
                .view()
                .unwrap()
                .read("screen", "plain")
                .unwrap()
                .contains(text)
        );
    }

    let latest = first_replica.cursor().unwrap();
    assert!(fixture.embedded.unshare(fixture.session));
    fixture
        .sessions
        .get_mut(&fixture.session)
        .unwrap()
        .feed(b"unshared")
        .unwrap();
    fixture
        .sessions
        .get_mut(&second_id)
        .unwrap()
        .feed(b"B3")
        .unwrap();
    fixture
        .embedded
        .share(&mut fixture.sessions, fixture.session)
        .unwrap();
    fixture
        .response(Request::Attach {
            session: fixture.session,
        })
        .unwrap();
    for cursor in [stale, latest] {
        let Response::Update(update) = fixture
            .response(Request::Sync {
                since: Some(cursor),
            })
            .unwrap()
        else {
            panic!("replacement checkpoint");
        };
        assert!(update.cursor.sequence > latest.sequence);
        assert!(matches!(update.change, Change::Full(_)));
        assert!(matches!(
            fixture
                .dispatch(HostRequest::Remote(Request::Watch { since: cursor }))
                .unwrap(),
            Reply::Response(Response::Update(_))
        ));
    }
}

#[test]
fn cancelling_watch_releases_its_session_subscription() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Waker},
    };
    let mut fixture = Fixture::replay();
    let Response::Update(update) = fixture.response(Request::Sync { since: None }).unwrap() else {
        panic!("checkpoint");
    };
    let journal = fixture
        .embedded
        .state
        .as_ref()
        .unwrap()
        .attachments
        .state(fixture.session)
        .unwrap()
        .clone();
    {
        let mut watch = pin!(fixture.host.call(
            fixture.connection,
            crate::SecretKey::from_bytes(&[7; 32]).public(),
            Access::ALL,
            Request::Watch {
                since: update.cursor
            },
        ));
        let mut context = Context::from_waker(Waker::noop());
        assert!(watch.as_mut().poll(&mut context).is_pending());
        fixture.embedded.pump(&mut fixture.sessions).unwrap();
        assert!(watch.as_mut().poll(&mut context).is_pending());
        assert_eq!(journal.borrow().changed.receiver_count(), 1);
    }
    assert_eq!(journal.borrow().changed.receiver_count(), 0);
}

#[test]
fn watch_observes_output_published_before_its_pending_reply_is_received() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let mut fixture = Fixture::replay();
    let Response::Update(initial) = fixture.response(Request::Sync { since: None }).unwrap() else {
        panic!("checkpoint");
    };
    let since = initial.cursor;
    let mut replica = crate::Replica::new();
    replica.apply(initial).unwrap();
    let mut watch = pin!(fixture.host.call(
        fixture.connection,
        crate::SecretKey::from_bytes(&[7; 32]).public(),
        Access::ALL,
        Request::Watch { since },
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(watch.as_mut().poll(&mut context).is_pending());
    fixture.embedded.pump(&mut fixture.sessions).unwrap();
    // Publish after the owner has replied, but before the client sees Pending.
    fixture
        .sessions
        .get_mut(&fixture.session)
        .unwrap()
        .feed(b"early")
        .unwrap();
    fixture.embedded.pump(&mut fixture.sessions).unwrap();
    assert!(watch.as_mut().poll(&mut context).is_pending());
    fixture.embedded.pump(&mut fixture.sessions).unwrap();
    let Poll::Ready(Ok(Response::Update(update))) = watch.as_mut().poll(&mut context) else {
        panic!("watch lost the session notification");
    };
    replica.apply(update).unwrap();
    assert!(
        replica
            .session()
            .unwrap()
            .view()
            .unwrap()
            .read("screen", "plain")
            .unwrap()
            .contains("early")
    );
}

#[test]
fn cancellation_and_shutdown_do_not_strand_requests_or_apply_canceled_input() {
    let mut fixture = Fixture::new();
    let receive = fixture.enqueue(HostRequest::Remote(Request::Input {
        id: Uuid::new_v4(),
        bytes: b"canceled".to_vec(),
    }));
    drop(receive);
    fixture.embedded.pump(&mut fixture.sessions).unwrap();
    assert_eq!(fixture.accepted_bytes(), 0);

    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let Response::Update(update) = fixture.response(Request::Sync { since: None }).unwrap() else {
        panic!("state")
    };
    let mut watch = pin!(fixture.host.call(
        fixture.connection,
        crate::SecretKey::from_bytes(&[7; 32]).public(),
        Access::ALL,
        Request::Watch {
            since: update.cursor
        },
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(watch.as_mut().poll(&mut context).is_pending());
    fixture.embedded.pump(&mut fixture.sessions).unwrap();
    assert!(watch.as_mut().poll(&mut context).is_pending());
    fixture.embedded.shutdown();
    assert!(matches!(
        watch.as_mut().poll(&mut context),
        Poll::Ready(Err(_))
    ));
    assert!(fixture.sessions[&fixture.session].is_alive());
    assert!(fixture.sessions[&fixture.session].is_recording());
}

#[test]
fn recording_permission_guards_cached_ranges_and_in_flight_replies() {
    use crate::artifact::Kind;
    let mut fixture = Fixture::new();
    assert!(
        fixture
            .artifact(Request::Export {
                kind: Kind::Recording
            })
            .is_err()
    );
    assert!(fixture.sessions[&fixture.session].is_recording());
    fixture
        .sessions
        .get_mut(&fixture.session)
        .unwrap()
        .resize(90, 26, 8, 16)
        .unwrap();
    fixture
        .embedded
        .allow_recording_export(fixture.session, true)
        .unwrap();
    let Response::Export(manifest) = fixture
        .artifact(Request::Export {
            kind: Kind::Recording,
        })
        .unwrap()
    else {
        panic!("recording")
    };
    let Reply::Artifact(guard, receive) = fixture
        .dispatch(HostRequest::Remote(Request::Artifact {
            id: manifest.id,
            offset: 0,
        }))
        .unwrap()
    else {
        panic!("range")
    };
    assert!(receive.blocking_recv().unwrap().is_ok());
    fixture
        .embedded
        .allow_recording_export(fixture.session, false)
        .unwrap();
    fixture
        .embedded
        .allow_recording_export(fixture.session, true)
        .unwrap();
    assert!(
        fixture
            .dispatch(HostRequest::ValidateArtifact(guard))
            .is_err(),
        "new consent must not revive an old response"
    );
    fixture
        .embedded
        .allow_recording_export(fixture.session, false)
        .unwrap();
    assert!(
        fixture
            .artifact(Request::Artifact {
                id: manifest.id,
                offset: 0
            })
            .is_err()
    );
    fixture.embedded.unshare(fixture.session);
    fixture
        .embedded
        .share(&mut fixture.sessions, fixture.session)
        .unwrap();
    fixture
        .response(Request::Attach {
            session: fixture.session,
        })
        .unwrap();
    assert!(
        fixture
            .artifact(Request::Artifact {
                id: manifest.id,
                offset: 0
            })
            .is_err()
    );
}

#[test]
fn malformed_owner_mapping_never_exposes_a_different_session() {
    let mut fixture = Fixture::new();
    let unrelated = Session::replay(Default::default()).unwrap();
    fixture.sessions.insert(fixture.session, unrelated);
    fixture.embedded.pump(&mut fixture.sessions).unwrap();
    let Response::Sessions(sessions) = fixture.response(Request::List).unwrap() else {
        panic!("list")
    };
    assert!(sessions.is_empty());
    assert!(
        fixture
            .embedded
            .share(&mut fixture.sessions, fixture.session)
            .is_err()
    );
    assert!(fixture.response(Request::Checkpoint).is_err());
}

#[test]
fn full_mailbox_rejects_work_without_mutating_sessions() {
    let mut fixture = Fixture::new();
    let mut pending = Vec::new();
    for _ in 0..fixture.embedded.config.mailbox_capacity.get() {
        pending.push(fixture.enqueue(HostRequest::Remote(Request::List)));
    }
    let (reply, _) = oneshot::channel();
    let result = fixture.host.owner.send(Call {
        connection: fixture.connection,
        peer: crate::SecretKey::from_bytes(&[7; 32]).public(),
        access: Access::ALL,
        request: HostRequest::Remote(Request::Input {
            id: Uuid::new_v4(),
            bytes: b"not-admitted".to_vec(),
        }),
        expected: None,
        reply,
    });
    assert!(matches!(result, Err(mpsc::TrySendError::Full(_))));
    drop(pending);
    fixture.embedded.pump(&mut fixture.sessions).unwrap();
    assert_eq!(fixture.accepted_bytes(), 0);
    assert!(fixture.sessions[&fixture.session].is_alive());
}

#[test]
fn shutdown_interrupts_artifact_wait_without_waiting_for_export_io() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let mut fixture = Fixture::new();
    fixture
        .embedded
        .allow_recording_export(fixture.session, true)
        .unwrap();
    let release = fixture.embedded.state.as_mut().unwrap().artifacts.pause();
    let mut export = pin!(fixture.host.call(
        fixture.connection,
        crate::SecretKey::from_bytes(&[7; 32]).public(),
        Access::ALL,
        Request::Export {
            kind: crate::artifact::Kind::Recording
        },
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(export.as_mut().poll(&mut context).is_pending());
    fixture.embedded.pump(&mut fixture.sessions).unwrap();
    assert!(export.as_mut().poll(&mut context).is_pending());
    fixture.embedded.shutdown();
    assert!(matches!(
        export.as_mut().poll(&mut context),
        Poll::Ready(Err(_))
    ));
    drop(release);
}
