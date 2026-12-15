use super::*;

#[test]
fn resize_and_screen_changes_reset_the_baseline() {
    let mut session = session(8, 2);
    let mut cursor = FrameDeltaCursor::new();
    let mut reconstructed = None;
    apply(
        &mut reconstructed,
        session.frame_delta(&mut cursor).unwrap(),
    );
    session.resize(6, 3, 1, 1).unwrap();
    let delta = session.frame_delta(&mut cursor).unwrap();
    assert!(delta.is_reset());
    apply(&mut reconstructed, delta);
    assert_session_frame(&mut session, &reconstructed);
    session.feed(b"\x1b[?1049hnew screen").unwrap();
    let delta = session.frame_delta(&mut cursor).unwrap();
    assert!(delta.is_reset());
    apply(&mut reconstructed, delta);
    assert_session_frame(&mut session, &reconstructed);
}

#[test]
fn independent_observers_and_view_rebinds_have_separate_baselines() {
    let mut owner = session(8, 2);
    let mut first = FrameDeltaCursor::new();
    let mut second = FrameDeltaCursor::new();
    let mut first_frame = None;
    let mut second_frame = None;
    apply(&mut first_frame, owner.frame_delta(&mut first).unwrap());
    apply(&mut second_frame, owner.frame_delta(&mut second).unwrap());
    assert_ne!(first.token(), second.token());
    owner.feed(b"first").unwrap();
    apply(&mut first_frame, owner.frame_delta(&mut first).unwrap());
    owner.feed(b"\r\nsecond").unwrap();
    apply(&mut second_frame, owner.frame_delta(&mut second).unwrap());
    assert_session_frame(&mut owner, &second_frame);
    apply(&mut first_frame, owner.frame_delta(&mut first).unwrap());
    assert_eq!(first_frame, second_frame);

    let mut view = owner.view().unwrap();
    let mut view_frame = None;
    apply(&mut view_frame, view.frame_delta(&mut first).unwrap());
    owner.feed(b"!").unwrap();
    apply(&mut view_frame, view.frame_delta(&mut first).unwrap());
    assert_eq!(
        view_frame.as_ref().unwrap(),
        &serde_json::to_value(view.frame().unwrap()).unwrap()
    );
    view.bind(&owner).unwrap();
    let rebound = view.frame_delta(&mut first).unwrap();
    assert!(rebound.is_reset());
    apply(&mut view_frame, rebound);
    assert_eq!(
        view_frame.as_ref().unwrap(),
        &serde_json::to_value(view.frame().unwrap()).unwrap()
    );
    let mut other_view = owner.view().unwrap();
    assert!(other_view.frame_delta(&mut first).unwrap().is_reset());
    let other_owner = session(8, 2);
    view.bind(&other_owner).unwrap();
    assert!(view.frame_delta(&mut first).unwrap().is_reset());
}

#[test]
fn lost_or_foreign_delivery_tokens_force_a_complete_reset() {
    let mut session = session(8, 2);
    let mut cursor = FrameDeltaCursor::new();
    let mut reconstructed = None;
    apply(
        &mut reconstructed,
        session.frame_delta(&mut cursor).unwrap(),
    );
    let delivered = cursor.token();
    assert!(cursor.resume_from(delivered));
    session.feed(b"lost").unwrap();
    drop(session.frame_delta(&mut cursor).unwrap());
    assert!(!cursor.resume_from(delivered));
    let reset = session.frame_delta(&mut cursor).unwrap();
    assert!(reset.is_reset());
    apply(&mut reconstructed, reset);
    assert_session_frame(&mut session, &reconstructed);

    let mut other = FrameDeltaCursor::new();
    drop(session.frame_delta(&mut other).unwrap());
    assert!(!cursor.resume_from(other.token()));
    assert!(session.frame_delta(&mut cursor).unwrap().is_reset());
    assert!(!cursor.resume_from(None));
    assert!(session.frame_delta(&mut cursor).unwrap().is_reset());
}

#[test]
fn revision_rewind_and_sequence_rollover_reset_delivery_identity() {
    let owner = session(1, 1);
    let identity = FrameIdentity::Session { id: owner.id() };
    let mut frame = Frame {
        revision: 2,
        ..Frame::default()
    };
    let mut cursor = FrameDeltaCursor::new();
    let mut reconstructed = None;
    apply(&mut reconstructed, cursor.capture(identity, &frame));
    frame.revision = 1;
    let delta = cursor.capture(identity, &frame);
    assert!(delta.is_reset());
    apply(&mut reconstructed, delta);

    let old_token = cursor.token().unwrap();
    cursor.sequence = u64::MAX;
    let delta = cursor.capture(identity, &frame);
    assert!(delta.is_reset());
    assert_eq!(delta.token.sequence, 1);
    assert_ne!(delta.token.observer, old_token.observer);
    apply(&mut reconstructed, delta);
    assert_eq!(
        reconstructed.as_ref().unwrap(),
        &serde_json::to_value(&frame).unwrap()
    );
    assert!(!cursor.resume_from(Some(old_token)));
    assert!(cursor.capture(identity, &frame).is_reset());
}
