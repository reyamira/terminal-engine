use super::*;
use crate::{SemanticCursor, SemanticUpdate};

fn update(host: &mut HostOwner, connection: Uuid, since: Option<SemanticCursor>) -> SemanticUpdate {
    let Response::SemanticUpdate(update) =
        respond(host, connection, Request::SemanticWatch { since }).unwrap()
    else {
        panic!("semantic update")
    };
    update
}

#[test]
fn semantic_pages_preserve_transient_evidence_and_report_eviction() {
    let (mut host, session, _) = owner();
    host.scheduler
        .with_session(session, |source| source.set_semantic_timeline_capacity(512))
        .unwrap();
    let connection = Uuid::new_v4();
    respond(&mut host, connection, Request::Attach { session }).unwrap();
    let initial = update(&mut host, connection, None);
    assert!(initial.snapshot.is_some() && initial.timeline.entries.is_empty());
    host.scheduler
        .with_session(session, |source| {
            let mut output = Vec::new();
            for n in 0..257 {
                output.extend_from_slice(format!("\x1b]2;title-{n}\x07").as_bytes());
            }
            source.feed(&output).unwrap();
        })
        .unwrap();
    let expected = host
        .scheduler
        .session(session)
        .unwrap()
        .semantic_timeline(initial.cursor.revision);
    let mut cursor = initial.cursor;
    let mut entries = Vec::new();
    while cursor.revision < expected.next_revision {
        let page = update(&mut host, connection, Some(cursor));
        assert!(page.timeline.entries.len() <= crate::MAX_SEMANTIC_ENTRIES);
        assert!(!page.timeline.gap && page.snapshot.is_none());
        assert!(page.cursor.revision > cursor.revision);
        cursor = page.cursor;
        entries.extend(page.timeline.entries);
    }
    assert_eq!(entries, expected.entries);
    host.scheduler
        .with_session(session, |source| source.set_semantic_timeline_capacity(2))
        .unwrap();
    let gap = update(&mut host, connection, Some(initial.cursor));
    assert!(gap.timeline.gap && gap.snapshot.is_some());
    assert_eq!(gap.timeline.entries.len(), 2);
    assert_eq!(
        gap.snapshot.unwrap().intelligence.title.unwrap().text,
        "title-256"
    );
}

#[test]
fn semantic_wait_rechecks_notifications_and_attachment_revocation() {
    let (mut host, session, other) = owner();
    host.scheduler
        .with_session(session, |source| source.feed(b"plain").unwrap())
        .unwrap();
    host.publish_changes();
    let connection = Uuid::new_v4();
    respond(&mut host, connection, Request::Attach { session }).unwrap();
    let initial = update(&mut host, connection, None);
    let request = Request::SemanticWatch {
        since: Some(initial.cursor),
    };
    let Reply::Pending(handle, mut changed) =
        dispatch(&mut host, connection, request.clone(), None).unwrap()
    else {
        panic!("idle semantic watch must wait")
    };
    host.publish_changes();
    assert!(!changed.has_changed().unwrap());
    host.scheduler
        .with_session(session, |source| source.set_semantic_timeline_capacity(8))
        .unwrap();
    host.publish_changes();
    assert!(changed.has_changed().unwrap());
    changed.borrow_and_update();
    let enabled = update(&mut host, connection, Some(initial.cursor));
    assert!(enabled.cursor.enabled);
    let pending = Request::SemanticWatch {
        since: Some(enabled.cursor),
    };
    assert!(matches!(
        dispatch(&mut host, connection, pending.clone(), None).unwrap(),
        Reply::Pending(..)
    ));
    respond(&mut host, connection, Request::Attach { session: other }).unwrap();
    assert!(changed.has_changed().unwrap());
    assert!(dispatch(&mut host, connection, pending, Some(handle)).is_err());
}

#[test]
fn semantic_history_permission_and_session_identity_are_required() {
    let (mut host, session, other) = owner();
    let connection = Uuid::new_v4();
    respond(&mut host, connection, Request::Attach { session }).unwrap();
    for since in [
        None,
        Some(SemanticCursor {
            session,
            revision: 0,
            enabled: false,
        }),
    ] {
        let (reply, _) = oneshot::channel();
        assert!(matches!(
            host.dispatch(&mut Call {
                connection,
                peer: peer(1),
                access: Access::READ_ONLY,
                request: HostRequest::Remote(Request::SemanticWatch { since }),
                expected: None,
                reply,
            }),
            Err(Error::Denied)
        ));
    }
    for (cursor_session, revision) in [(other, 0), (session, u64::MAX)] {
        assert!(
            respond(
                &mut host,
                connection,
                Request::SemanticWatch {
                    since: Some(SemanticCursor {
                        session: cursor_session,
                        revision,
                        enabled: false
                    }),
                }
            )
            .is_err()
        );
    }
}

#[test]
fn disabling_capture_revokes_retained_semantic_reports_and_exposes_gap() {
    let (mut host, session, _) = owner();
    let connection = Uuid::new_v4();
    respond(&mut host, connection, Request::Attach { session }).unwrap();
    host.scheduler
        .with_session(session, |source| {
            source.set_semantic_timeline_capacity(8);
            source.feed(b"\x1b]2;private\x07").unwrap();
        })
        .unwrap();
    let initial = update(&mut host, connection, None);
    host.scheduler
        .with_session(session, |source| source.set_semantic_timeline_capacity(0))
        .unwrap();
    let disabled = update(&mut host, connection, Some(initial.cursor));
    assert!(!disabled.cursor.enabled && disabled.timeline.gap);
    assert!(disabled.timeline.entries.is_empty() && disabled.snapshot.is_some());
}
