use super::*;
use crate::Replica;

fn owner() -> (HostOwner, SessionId) {
    let journal = Rc::new(RefCell::new(Journal::default()));
    let sink = journal.clone();
    let mut source = Session::replay({
        let mut options: SessionOptions = SessionOptions::default();
        options.columns = 12;
        options.rows = 4;
        options
    })
    .unwrap();
    source
        .start_stream(
            stream::Options::default(),
            move |event: stream::Event<'_>| {
                sink.borrow_mut().event(event);
                Ok(())
            },
        )
        .unwrap();
    let mut scheduler = Scheduler::default();
    let session = scheduler.insert(source).unwrap();
    let mut attachments = AttachmentRegistry::new(NonZeroUsize::new(1).unwrap());
    attachments.insert(session, journal);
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
        session,
    )
}

fn feed(host: &mut HostOwner, session: SessionId, data: &[u8]) {
    host.scheduler
        .with_session(session, |source| source.feed(data).unwrap())
        .unwrap();
}

fn dispatch(host: &mut HostOwner, connection: Uuid, request: Request) -> Reply {
    let (reply, _) = oneshot::channel();
    host.dispatch(&mut Call {
        connection,
        peer: crate::SecretKey::from_bytes(&[1; 32]).public(),
        access: Access::ALL,
        request: HostRequest::Remote(request),
        expected: None,
        reply,
    })
    .unwrap()
}

#[test]
fn projection_removes_concealed_cells_links_metadata_and_inactive_state() {
    let (mut host, session) = owner();
    feed(
        &mut host,
        session,
        b"\x1b]2;private-title\x07\x1b]7;file:///private/path\x07private-primary\r\n",
    );
    for _ in 0..8 {
        feed(&mut host, session, b"private-history\r\n");
    }
    feed(&mut host, session, b"\x1b[?1049h\x1b[2J\x1b[H");
    feed(
        &mut host,
        session,
        "\x1b]8;;https://private.invalid/token\x1b\\A界e\u{301}B\x1b]8;;\x1b\\\x1b[2;1H\x1b[8msecret\x1b[28mZ\x1b[3;1HA\x1b[8m界\x1b[28mB\x1b[3;12H界Q".as_bytes(),
    );
    let update = host.visible_sync(session).unwrap();
    assert_ne!(update.cursor.sequence & journal::PROJECTED_SEQUENCE, 0);
    let Change::Full(bytes) = update.change else {
        panic!("projection must send a full checkpoint")
    };
    let recovered =
        persistence::RecoveredSnapshot::decode(&bytes, None, &Default::default()).unwrap();
    assert!(recovered.metadata().title.is_empty());
    assert!(recovered.metadata().cwd.is_none());
    let mut projected = recovered.restore(SessionOptions::default()).unwrap();
    let mut view = projected.view().unwrap();
    let frame = view.frame().unwrap();
    assert_eq!(frame.lines[0].cells[0].text, "A");
    assert_eq!(frame.lines[0].cells[1].text, "界");
    assert_eq!(frame.lines[0].cells[1].width, 2);
    assert_eq!(frame.lines[0].cells[3].text, "e\u{301}");
    assert_eq!(frame.lines[0].cells[4].text, "B");
    for cell in &frame.lines[1].cells[..6] {
        assert_eq!(cell.text, " ");
        assert!(!cell.invisible);
    }
    assert_eq!(frame.lines[1].cells[6].text, "Z");
    assert_eq!(frame.lines[2].cells[0].text, "A");
    assert_eq!(frame.lines[2].cells[1].text, " ");
    assert_eq!(frame.lines[2].cells[2].text, " ");
    assert_eq!(frame.lines[2].cells[3].text, "B");
    assert_eq!(frame.lines[2].cells[11].text, " ");
    assert_eq!(frame.lines[3].cells[0].text, "界");
    assert_eq!(frame.lines[3].cells[2].text, "Q");
    let text = view.screen_text().unwrap();
    assert!(!text.contains("secret"));
    assert!(!text.contains("private"));
    assert!(
        !view
            .read(
                terminal_engine::ReadScope::Screen,
                terminal_engine::ReadFormat::Vt
            )
            .unwrap()
            .contains("private.invalid")
    );
    assert!(
        view.read(
            terminal_engine::ReadScope::History,
            terminal_engine::ReadFormat::Plain
        )
        .unwrap()
        .is_empty()
    );
    projected.feed(b"\x1b[?1049l").unwrap();
    assert!(
        !projected
            .view()
            .unwrap()
            .screen_text()
            .unwrap()
            .contains("private")
    );
}

#[test]
fn projected_cursor_requires_full_normal_sync_and_watch_before_resuming_deltas() {
    let (mut host, session) = owner();
    feed(&mut host, session, b"primary\x1b[?1049h\x1b[Hpublic");
    let connection = Uuid::new_v4();
    dispatch(&mut host, connection, Request::Attach { session });
    let projected = host.visible_sync(session).unwrap();
    assert!(matches!(
        dispatch(
            &mut host,
            connection,
            Request::ViewWatch {
                since: projected.cursor
            }
        ),
        Reply::Pending(..)
    ));
    let mut replicas = Vec::new();
    for request in [
        Request::Sync {
            since: Some(projected.cursor),
        },
        Request::Watch {
            since: projected.cursor,
        },
    ] {
        let Reply::Response(Response::Update(update)) = dispatch(&mut host, connection, request)
        else {
            panic!("normal sync and watch must return immediately")
        };
        assert!(matches!(update.change, Change::Full(_)));
        assert_eq!(update.cursor.sequence & journal::PROJECTED_SEQUENCE, 0);
        let mut replica = Replica::new();
        replica.apply(projected.clone()).unwrap();
        replica.apply(update).unwrap();
        replicas.push(replica);
    }
    feed(&mut host, session, b"\x1b[?1049l-updated");
    for mut replica in replicas {
        let update = host.sync(session, replica.cursor()).unwrap();
        assert!(matches!(update.change, Change::Delta(_)));
        replica.apply(update).unwrap();
        let text = replica
            .session()
            .unwrap()
            .view()
            .unwrap()
            .screen_text()
            .unwrap();
        assert!(text.contains("primary-upda"));
        assert!(!text.contains("public"));
    }
}
