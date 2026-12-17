use super::*;
fn session_id() -> SessionId {
    serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap()
}
fn room() -> (Room, SessionId, Uuid, Uuid, Uuid) {
    let mut room = Room::default();
    let session = session_id();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let observer = Uuid::new_v4();
    let peer = crate::SecretKey::from_bytes(&[1; 32]).public();
    room.join(first, peer, Access::ALL).unwrap();
    room.join(second, peer, Access::ALL).unwrap();
    room.join(observer, peer, Access::READ_ONLY).unwrap();
    room.set_writer(Some(first));
    (room, session, first, second, observer)
}
#[test]
fn observers_cannot_escalate_and_notifications_are_recipient_scoped() {
    let (mut room, session, first, second, observer) = room();
    let cursor = room.snapshot(session, observer, None).unwrap().cursor;
    assert!(matches!(
        room.command(observer, &Command::RequestControl, 80, 24),
        Err(Error::Denied)
    ));
    assert!(matches!(room.target(first, observer), Err(Error::Denied)));
    assert!(matches!(room.target(second, first), Err(Error::Denied)));
    room.command(
        first,
        &Command::Notify {
            participant: Some(second),
            text: "private".into(),
        },
        80,
        24,
    )
    .unwrap();
    assert!(
        room.snapshot(session, observer, Some(cursor))
            .unwrap()
            .events
            .is_empty()
    );
    assert!(matches!(
        room.snapshot(session, second, Some(cursor)).unwrap().events[0].kind,
        EventKind::Notification { .. }
    ));
    assert!(
        room.snapshot(session, second, None)
            .unwrap()
            .events
            .is_empty()
    );
}
#[test]
fn annotations_are_author_owned_bounded_and_removed_on_disconnect() {
    let (mut room, session, first, second, _) = room();
    let selection = Selection {
        start: Point { row: 0, column: 0 },
        end: Point { row: 1, column: 2 },
    };
    for _ in 0..8 {
        room.command(
            first,
            &Command::Annotate {
                id: Uuid::new_v4(),
                selection,
                text: "note".into(),
            },
            80,
            24,
        )
        .unwrap();
    }
    let id = room.snapshot(session, first, None).unwrap().annotations[0].id;
    assert!(matches!(
        room.command(second, &Command::RemoveAnnotation { id }, 80, 24),
        Err(Error::Denied)
    ));
    assert!(matches!(
        room.command(
            first,
            &Command::Annotate {
                id: Uuid::new_v4(),
                selection,
                text: "full".into()
            },
            80,
            24
        ),
        Err(Error::Busy)
    ));
    assert!(
        room.command(
            second,
            &Command::Cursor {
                point: Some(Point { row: 24, column: 0 })
            },
            80,
            24
        )
        .is_err()
    );
    assert!(
        room.command(
            second,
            &Command::Presence {
                name: "\u{1b}unsafe".into()
            },
            80,
            24
        )
        .is_err()
    );
    room.command(first, &Command::RequestControl, 80, 24)
        .unwrap();
    room.leave(first);
    let snapshot = room.snapshot(session, second, None).unwrap();
    assert!(snapshot.annotations.is_empty());
    assert!(snapshot.requests.is_empty());
    assert_eq!(snapshot.writer, None);
}
#[test]
fn retained_events_report_gaps_and_requests_do_not_accumulate() {
    let (mut room, session, first, second, _) = room();
    let cursor = room.snapshot(session, first, None).unwrap().cursor;
    for _ in 0..200 {
        room.command(second, &Command::RequestControl, 80, 24)
            .unwrap();
        room.command(
            second,
            &Command::Notify {
                participant: None,
                text: "bounded".into(),
            },
            80,
            24,
        )
        .unwrap();
    }
    let snapshot = room.snapshot(session, first, Some(cursor)).unwrap();
    assert!(snapshot.gap);
    assert_eq!(snapshot.events.len(), MAX_EVENTS);
    assert_eq!(snapshot.requests.len(), 1);
    let wrong = Cursor {
        session: session_id(),
        ..snapshot.cursor
    };
    assert!(room.snapshot(session, first, Some(wrong)).is_err());
    let wrong_incarnation = Cursor {
        incarnation: Uuid::new_v4(),
        ..snapshot.cursor
    };
    assert!(
        room.snapshot(session, first, Some(wrong_incarnation))
            .is_err()
    );
}
