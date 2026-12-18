use super::*;
use crate::{HostTransport, PtySize, SessionOptions};
use std::{
    cell::RefCell,
    io::{self, Write},
    num::NonZeroUsize,
    rc::Rc,
};
mod combined;
mod extended;
mod failures;

struct CaptureTransport(Rc<RefCell<Vec<u8>>>);
impl Write for CaptureTransport {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl HostTransport for CaptureTransport {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}
fn attached() -> (Session, Rc<RefCell<Vec<u8>>>) {
    let bytes = Rc::new(RefCell::new(Vec::new()));
    let session = Session::attach(
        SessionOptions {
            columns: 30,
            rows: 3,
            ..SessionOptions::default()
        },
        CaptureTransport(bytes.clone()),
    )
    .unwrap();
    (session, bytes)
}
fn owned(session: &mut Session) -> InteractionController {
    let mut controller = InteractionController::for_session(session);
    controller
        .set_input_ownership(InteractionTarget::Session(session), InputOwnership::Owned)
        .unwrap();
    controller
        .handle(
            InteractionTarget::Session(session),
            InteractionEvent::Focus(true),
            Instant::now(),
        )
        .unwrap();
    controller
}
fn pointer(action: PointerAction, column: i32, row: i32) -> PointerEvent {
    PointerEvent {
        action,
        column,
        row,
        column_fraction: 0.5,
        row_fraction: 0.5,
        modifiers: 0,
        click_count: 1,
        force_selection: false,
    }
}
fn key(action: KeyAction) -> KeyInput {
    KeyInput {
        action,
        physical_key: PhysicalKey::A,
        modifiers: 0,
        consumed_modifiers: 0,
        unshifted_codepoint: Some('a'),
        text: String::new(),
        composing: false,
    }
}
fn dispatch(
    controller: &mut InteractionController,
    session: &mut Session,
    event: InteractionEvent,
) -> InteractionEffect {
    controller
        .handle(InteractionTarget::Session(session), event, Instant::now())
        .unwrap()
}

#[test]
fn application_mouse_and_host_selection_keep_their_captured_route() {
    let (mut session, bytes) = attached();
    session.feed(b"alpha beta\x1b[?1000h\x1b[?1006h").unwrap();
    let mut controller = owned(&mut session);
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Pointer(pointer(PointerAction::Press(MouseButton::Left), 1, 0)),
    );
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Pointer(pointer(PointerAction::Release(MouseButton::Left), 1, 0)),
    );
    assert_eq!(&*bytes.borrow(), b"\x1b[<0;2;1M\x1b[<0;2;1m");
    bytes.borrow_mut().clear();
    let mut press = pointer(PointerAction::Press(MouseButton::Left), 1, 0);
    press.force_selection = true;
    press.click_count = 2;
    assert!(
        matches!(dispatch(&mut controller, &mut session, InteractionEvent::Pointer(press)), InteractionEffect::SelectionChanged(text) if text == "alpha")
    );
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Pointer(pointer(PointerAction::Move, 8, 0)),
    );
    assert_eq!(session.selection_text().unwrap(), "alpha beta");
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Pointer(pointer(PointerAction::Release(MouseButton::Left), 8, 0)),
    );
    assert!(bytes.borrow().is_empty());
}

#[test]
fn read_only_and_binding_checks_prevent_input_but_allow_native_selection() {
    let (mut session, bytes) = attached();
    session
        .feed(b"alpha beta\x1b[?1000h\x1b[?1006h\x1b[?1004h")
        .unwrap();
    let mut controller = InteractionController::for_session(&session);
    dispatch(&mut controller, &mut session, InteractionEvent::Focus(true));
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::CommitText("blocked".into())
        ),
        InteractionEffect::Ignored(IgnoreReason::ReadOnly)
    ));
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::RequestPaste
        ),
        InteractionEffect::Ignored(IgnoreReason::ReadOnly)
    ));
    let mut press = pointer(PointerAction::Press(MouseButton::Left), 2, 0);
    press.click_count = 3;
    assert!(
        matches!(dispatch(&mut controller, &mut session, InteractionEvent::Pointer(press)), InteractionEffect::SelectionChanged(text) if text == "alpha beta")
    );
    assert!(bytes.borrow().is_empty());
    let mut other = Session::replay(SessionOptions::default()).unwrap();
    assert!(
        controller
            .handle(
                InteractionTarget::Session(&mut other),
                InteractionEvent::Copy,
                Instant::now()
            )
            .is_err()
    );
    let mut view = session.view().unwrap();
    let mut observer = InteractionController::for_view(&view);
    assert!(
        observer
            .set_input_ownership(InteractionTarget::View(&mut view), InputOwnership::Owned)
            .is_err()
    );
    view.bind(&other).unwrap();
    assert!(
        observer
            .handle(
                InteractionTarget::View(&mut view),
                InteractionEvent::Copy,
                Instant::now()
            )
            .is_err()
    );
}

#[test]
fn autoscroll_has_one_due_step_and_cancels_on_release_or_focus_loss() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    session
        .feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix")
        .unwrap();
    let mut view = session.view().unwrap();
    let mut controller = InteractionController::for_view(&view);
    let now = Instant::now();
    assert_eq!(controller.next_deadline(), None);
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Pointer(pointer(PointerAction::Press(MouseButton::Left), 0, 1)),
            now,
        )
        .unwrap();
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Pointer(pointer(PointerAction::Move, 0, -1)),
            now,
        )
        .unwrap();
    let due = controller.next_deadline().unwrap();
    let before = view.viewport_offset().unwrap();
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Deadline,
            now,
        )
        .unwrap();
    assert_eq!(view.viewport_offset().unwrap(), before);
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Deadline,
            due + Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(view.viewport_offset().unwrap(), before + 1);
    assert!(controller.next_deadline().unwrap() > due + Duration::from_secs(1));
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Pointer(pointer(PointerAction::Release(MouseButton::Left), 0, -1)),
            due,
        )
        .unwrap();
    assert_eq!(controller.next_deadline(), None);
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Pointer(pointer(PointerAction::Press(MouseButton::Left), 0, 1)),
            due,
        )
        .unwrap();
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Pointer(pointer(PointerAction::Move, 0, -1)),
            due,
        )
        .unwrap();
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Focus(false),
            due,
        )
        .unwrap();
    assert_eq!(controller.next_deadline(), None);
    assert_eq!(session.info().viewport_offset, 0);
}

#[test]
fn ime_and_focus_use_host_ownership_without_duplicate_focus_reports() {
    let (mut session, bytes) = attached();
    session.feed(b"\x1b[?1004h").unwrap();
    let mut controller = owned(&mut session);
    assert_eq!(&*bytes.borrow(), b"\x1b[I");
    bytes.borrow_mut().clear();
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Preedit("日本".into()),
    );
    assert_eq!(session.frame().unwrap().preedit, "日本");
    assert!(bytes.borrow().is_empty());
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::CommitText("日本".into()),
    );
    assert_eq!(session.frame().unwrap().preedit, "");
    assert_eq!(&*bytes.borrow(), "日本".as_bytes());
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Preedit("compose".into()),
    );
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Focus(false),
    );
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Focus(false),
    );
    assert_eq!(session.frame().unwrap().preedit, "");
    assert_eq!(&*bytes.borrow(), "日本\x1b[O".as_bytes());
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::CommitText("blocked".into())
        ),
        InteractionEffect::Ignored(IgnoreReason::Unfocused)
    ));
    dispatch(&mut controller, &mut session, InteractionEvent::Focus(true));
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Preedit("cancel me".into()),
    );
    controller
        .set_input_ownership(
            InteractionTarget::Session(&mut session),
            InputOwnership::ReadOnly,
        )
        .unwrap();
    assert_eq!(session.frame().unwrap().preedit, "");
}

#[test]
fn paste_requires_fresh_clipboard_exchange_and_explicit_host_decision() {
    let (mut session, bytes) = attached();
    session.feed(b"\x1b[?2004h").unwrap();
    let mut controller = owned(&mut session);
    let InteractionEffect::ReadClipboard(token) = dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::RequestPaste,
    ) else {
        panic!()
    };
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::ProvidePaste {
                token,
                bytes: b"hello".to_vec()
            }
        ),
        InteractionEffect::ReviewPaste {
            bracketed: true,
            byte_len: 5,
            ..
        }
    ));
    assert!(bytes.borrow().is_empty());
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::DecidePaste {
            token,
            accept: true,
        },
    );
    assert_eq!(&*bytes.borrow(), b"\x1b[200~hello\x1b[201~");
    bytes.borrow_mut().clear();
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::DecidePaste {
                token,
                accept: true
            }
        ),
        InteractionEffect::Ignored(IgnoreReason::StalePaste)
    ));
    let InteractionEffect::ReadClipboard(token) = dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::RequestPaste,
    ) else {
        panic!()
    };
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ProvidePaste {
            token,
            bytes: b"a\nb\x1b".to_vec(),
        },
    );
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Focus(false),
    );
    dispatch(&mut controller, &mut session, InteractionEvent::Focus(true));
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::DecidePaste {
                token,
                accept: true
            }
        ),
        InteractionEffect::Ignored(IgnoreReason::StalePaste)
    ));
    assert!(bytes.borrow().is_empty());
}

#[test]
fn search_and_explicit_link_intents_stay_observer_local() {
    let mut session = Session::replay(SessionOptions::default()).unwrap();
    session
        .feed(b"\x1b]8;;https://example.test\x1b\\alpha\x1b]8;;\x1b\\ alpha")
        .unwrap();
    let mut view = session.view().unwrap();
    let mut controller = InteractionController::for_view(&view);
    let now = Instant::now();
    assert!(
        matches!(controller.handle(InteractionTarget::View(&mut view), InteractionEvent::Search("alpha".into()), now).unwrap(), InteractionEffect::SearchChanged(result) if result.total_matches == 2)
    );
    assert!(
        matches!(controller.handle(InteractionTarget::View(&mut view), InteractionEvent::SearchNavigate(SearchDirection::Previous), now).unwrap(), InteractionEffect::SearchChanged(result) if result.selected.is_some())
    );
    assert!(
        matches!(controller.handle(InteractionTarget::View(&mut view), InteractionEvent::ActivateLink { column: 0, row: 0 }, now).unwrap(), InteractionEffect::ActivateLink(intent) if intent.uri == "https://example.test" && intent.session_id == session.id())
    );
    assert_eq!(session.selection_text().unwrap(), "");
}

#[test]
fn scroll_routes_mouse_then_alternate_keys_but_read_only_stays_local() {
    let (mut session, bytes) = attached();
    session.feed(b"\x1b[?1000h\x1b[?1006h").unwrap();
    let mut controller = owned(&mut session);
    let scroll = ScrollEvent {
        delta: -1,
        column: 0,
        row: 0,
        modifiers: 0,
        force_local: false,
    };
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Scroll(scroll),
    );
    assert_eq!(&*bytes.borrow(), b"\x1b[<64;1;1M");
    bytes.borrow_mut().clear();
    session.feed(b"\x1b[?1000l\x1b[?1049h\x1b[?1007h").unwrap();
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Scroll(scroll),
    );
    assert_eq!(&*bytes.borrow(), b"\x1b[A");
    bytes.borrow_mut().clear();
    controller
        .set_input_ownership(
            InteractionTarget::Session(&mut session),
            InputOwnership::ReadOnly,
        )
        .unwrap();
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::Scroll(scroll)
        ),
        InteractionEffect::Scrolled
    ));
    assert!(bytes.borrow().is_empty());
}

#[test]
fn lease_revocation_and_transfer_cannot_reuse_or_reset_writer_authority() {
    let (mut session, bytes) = attached();
    session.feed(b"\x1b[?1002h\x1b[?1006h").unwrap();
    let mut registry =
        crate::attachment::AttachmentRegistry::<(), ()>::new(NonZeroUsize::new(2).unwrap());
    registry.insert(session.id(), ());
    let first = registry.attach(session.id()).unwrap();
    let old_lease = registry.claim_writer(&first).unwrap();
    let mut old = InteractionController::for_session(&session);
    let now = Instant::now();
    old.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Focus(true),
        now,
        &registry,
        &old_lease,
    )
    .unwrap();
    old.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Pointer(pointer(PointerAction::Press(MouseButton::Left), 0, 0)),
        now,
        &registry,
        &old_lease,
    )
    .unwrap();
    assert_eq!(old.input_ownership(), InputOwnership::ReadOnly);
    old.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Preedit("old writer".into()),
        now,
        &registry,
        &old_lease,
    )
    .unwrap();
    registry.revoke_writer(session.id()).unwrap();
    let second = registry.attach(session.id()).unwrap();
    let lease = registry.claim_writer(&second).unwrap();
    let mut new = InteractionController::for_session(&session);
    new.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Focus(true),
        now,
        &registry,
        &lease,
    )
    .unwrap();
    new.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Preedit("new writer".into()),
        now,
        &registry,
        &lease,
    )
    .unwrap();
    bytes.borrow_mut().clear();
    new.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Pointer(pointer(PointerAction::Move, 1, 0)),
        now,
        &registry,
        &lease,
    )
    .unwrap();
    assert!(
        bytes.borrow().is_empty(),
        "uncaptured motion must not inherit the old writer's pressed button"
    );
    new.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Pointer(pointer(PointerAction::Press(MouseButton::Left), 1, 0)),
        now,
        &registry,
        &lease,
    )
    .unwrap();
    bytes.borrow_mut().clear();
    old.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Pointer(pointer(PointerAction::Release(MouseButton::Left), 0, 0)),
        now,
        &registry,
        &old_lease,
    )
    .unwrap();
    assert!(bytes.borrow().is_empty());
    assert_eq!(session.frame().unwrap().preedit, "new writer");
    new.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Pointer(pointer(PointerAction::Move, 2, 0)),
        now,
        &registry,
        &lease,
    )
    .unwrap();
    assert_eq!(&*bytes.borrow(), b"\x1b[<32;3;1M");
    let invalid = pointer(PointerAction::Press(MouseButton::Left), 0, 0);
    let result = new.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Pointer(PointerEvent {
            column_fraction: f64::NAN,
            ..invalid
        }),
        now,
        &registry,
        &lease,
    );
    assert!(result.is_err());
    assert_eq!(new.input_ownership(), InputOwnership::ReadOnly);
    assert!(matches!(
        dispatch(
            &mut new,
            &mut session,
            InteractionEvent::CommitText("blocked".into())
        ),
        InteractionEffect::Ignored(IgnoreReason::ReadOnly)
    ));
}

#[test]
fn changing_a_lease_cancels_pending_paste_and_ime_on_the_same_controller() {
    let (mut session, bytes) = attached();
    let mut registry =
        crate::attachment::AttachmentRegistry::<(), ()>::new(NonZeroUsize::new(2).unwrap());
    registry.insert(session.id(), ());
    let attachment = registry.attach(session.id()).unwrap();
    let first = registry.claim_writer(&attachment).unwrap();
    let mut controller = InteractionController::for_session(&session);
    let now = Instant::now();
    controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Focus(true),
            now,
            &registry,
            &first,
        )
        .unwrap();
    controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Preedit("old".into()),
            now,
            &registry,
            &first,
        )
        .unwrap();
    let InteractionEffect::ReadClipboard(token) = controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::RequestPaste,
            now,
            &registry,
            &first,
        )
        .unwrap()
    else {
        panic!()
    };
    controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::ProvidePaste {
                token,
                bytes: b"old".to_vec(),
            },
            now,
            &registry,
            &first,
        )
        .unwrap();
    registry.revoke_writer(session.id()).unwrap();
    let second = registry.claim_writer(&attachment).unwrap();
    assert!(matches!(
        controller
            .handle_with_lease(
                InteractionTarget::Session(&mut session),
                InteractionEvent::DecidePaste {
                    token,
                    accept: true
                },
                now,
                &registry,
                &second
            )
            .unwrap(),
        InteractionEffect::Ignored(IgnoreReason::Unfocused)
    ));
    assert_eq!(session.frame().unwrap().preedit, "");
    assert!(bytes.borrow().is_empty());
    assert!(!controller.is_focused());
    controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Focus(true),
            now,
            &registry,
            &second,
        )
        .unwrap();
    controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Preedit("current".into()),
            now,
            &registry,
            &second,
        )
        .unwrap();
    controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Cancel,
            now,
            &registry,
            &first,
        )
        .unwrap();
    assert_eq!(session.frame().unwrap().preedit, "current");
    registry.revoke_writer(session.id()).unwrap();
    controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::CommitText("blocked".into()),
            now,
            &registry,
            &second,
        )
        .unwrap();
    assert_eq!(session.frame().unwrap().preedit, "");
    assert!(bytes.borrow().is_empty());
}

#[test]
fn keyboard_uses_application_modes_and_composing_keys_preserve_ime() {
    let (mut session, bytes) = attached();
    session.feed(b"\x1b[?1h").unwrap();
    let mut controller = owned(&mut session);
    let key = |composing| crate::KeyInput {
        action: crate::KeyAction::Press,
        physical_key: crate::PhysicalKey::ArrowUp,
        modifiers: 0,
        consumed_modifiers: 0,
        unshifted_codepoint: None,
        text: String::new(),
        composing,
    };
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Keyboard(key(false)),
    );
    assert_eq!(&*bytes.borrow(), b"\x1bOA");
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Preedit("compose".into()),
    );
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Keyboard(key(true)),
    );
    assert_eq!(session.frame().unwrap().preedit, "compose");
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Focus(false),
    );
    assert_eq!(session.frame().unwrap().preedit, "");
    bytes.borrow_mut().clear();
    controller
        .set_input_ownership(
            InteractionTarget::Session(&mut session),
            InputOwnership::ReadOnly,
        )
        .unwrap();
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::Keyboard(key(false))
        ),
        InteractionEffect::Ignored(IgnoreReason::ReadOnly)
    ));
    assert!(bytes.borrow().is_empty());
}

#[test]
fn scroll_dispatch_rejects_unbounded_work_before_any_input() {
    let (mut session, bytes) = attached();
    session.feed(b"\x1b[?1000h\x1b[?1006h").unwrap();
    let mut controller = owned(&mut session);
    assert!(
        controller
            .handle(
                InteractionTarget::Session(&mut session),
                InteractionEvent::Scroll(ScrollEvent {
                    delta: i32::MIN,
                    column: 0,
                    row: 0,
                    modifiers: 0,
                    force_local: false,
                }),
                Instant::now()
            )
            .is_err()
    );
    assert!(bytes.borrow().is_empty());
}

#[test]
fn hover_deduplication_and_multi_button_capture_survive_controller_routing() {
    let (mut session, bytes) = attached();
    session.feed(b"\x1b[?1003h\x1b[?1006h").unwrap();
    let mut controller = owned(&mut session);
    let hover = pointer(PointerAction::Move, 1, 0);
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Pointer(hover),
    );
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Pointer(hover),
    );
    assert_eq!(&*bytes.borrow(), b"\x1b[<35;2;1M");
    bytes.borrow_mut().clear();
    for action in [
        PointerAction::Press(MouseButton::Left),
        PointerAction::Press(MouseButton::Right),
        PointerAction::Release(MouseButton::Left),
    ] {
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::Pointer(pointer(action, 1, 0)),
        );
    }
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Pointer(pointer(PointerAction::Move, 2, 0)),
    );
    assert_eq!(
        &*bytes.borrow(),
        b"\x1b[<0;2;1M\x1b[<2;2;1M\x1b[<0;2;1m\x1b[<34;3;1M"
    );
}

#[test]
fn native_drag_cancellation_stops_deadlines_after_a_screen_switch() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    session
        .feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive")
        .unwrap();
    let mut view = session.view().unwrap();
    let mut controller = InteractionController::for_view(&view);
    let now = Instant::now();
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Pointer(pointer(PointerAction::Press(MouseButton::Left), 0, 1)),
            now,
        )
        .unwrap();
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Pointer(pointer(PointerAction::Move, 0, -1)),
            now,
        )
        .unwrap();
    let due = controller.next_deadline().unwrap();
    session.feed(b"\x1b[?1049h").unwrap();
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Deadline,
            due,
        )
        .unwrap();
    assert_eq!(controller.next_deadline(), None);
}

#[test]
fn paste_mode_changes_require_new_review_tokens_in_both_directions() {
    for initial_bracketed in [false, true] {
        let (mut session, output) = attached();
        if initial_bracketed {
            session.feed(b"\x1b[?2004h").unwrap();
        }
        let mut controller = owned(&mut session);
        let InteractionEffect::ReadClipboard(first) = dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::RequestPaste,
        ) else {
            panic!()
        };
        assert!(matches!(
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::ProvidePaste {
                    token: first,
                    bytes: b"one two".to_vec(),
                },
            ),
            InteractionEffect::ReviewPaste { bracketed, .. } if bracketed == initial_bracketed
        ));
        session
            .feed(if initial_bracketed {
                b"\x1b[?2004l"
            } else {
                b"\x1b[?2004h"
            })
            .unwrap();
        let InteractionEffect::ReviewPaste {
            token: second,
            bracketed,
            contains_line_breaks,
            ..
        } = dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::DecidePaste {
                token: first,
                accept: true,
            },
        )
        else {
            panic!()
        };
        assert_ne!(first, second);
        assert_eq!(bracketed, !initial_bracketed);
        assert!(!contains_line_breaks);
        assert!(output.borrow().is_empty());
        assert!(matches!(
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::DecidePaste {
                    token: first,
                    accept: true,
                },
            ),
            InteractionEffect::Ignored(IgnoreReason::StalePaste)
        ));
        assert!(matches!(
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::DecidePaste {
                    token: second,
                    accept: true,
                },
            ),
            InteractionEffect::InputSent
        ));
        assert_eq!(
            output.borrow().as_slice(),
            if initial_bracketed {
                b"one two".as_slice()
            } else {
                b"\x1b[200~one two\x1b[201~".as_slice()
            }
        );
    }
}

#[test]
fn standalone_transfers_require_each_writer_to_gain_its_own_focus() {
    let (mut session, output) = attached();
    session.feed(b"\x1b[?1004h").unwrap();
    let mut first = owned(&mut session);
    let mut second = InteractionController::for_session(&session);
    dispatch(&mut second, &mut session, InteractionEvent::Focus(true));
    second
        .set_input_ownership(
            InteractionTarget::Session(&mut session),
            InputOwnership::Owned,
        )
        .unwrap();
    output.borrow_mut().clear();
    for controller in [&mut first, &mut second] {
        assert!(matches!(
            dispatch(
                controller,
                &mut session,
                InteractionEvent::CommitText("blocked".into())
            ),
            InteractionEffect::Ignored(IgnoreReason::Unfocused)
        ));
    }
    dispatch(&mut second, &mut session, InteractionEvent::Focus(true));
    assert_eq!(output.borrow().as_slice(), b"\x1b[I");
    dispatch(&mut first, &mut session, InteractionEvent::Focus(false));
    assert_eq!(output.borrow().as_slice(), b"\x1b[I");
    second
        .set_input_ownership(
            InteractionTarget::Session(&mut session),
            InputOwnership::ReadOnly,
        )
        .unwrap();
    second
        .set_input_ownership(
            InteractionTarget::Session(&mut session),
            InputOwnership::Owned,
        )
        .unwrap();
    assert!(!second.is_focused());
    assert!(matches!(
        dispatch(
            &mut second,
            &mut session,
            InteractionEvent::CommitText("blocked".into())
        ),
        InteractionEffect::Ignored(IgnoreReason::Unfocused)
    ));
    dispatch(&mut second, &mut session, InteractionEvent::Focus(true));
    assert_eq!(output.borrow().as_slice(), b"\x1b[I\x1b[O\x1b[I");
    second
        .handle_authorized(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Focus(true),
            Instant::now(),
            |_| false,
        )
        .unwrap();
    assert!(!second.is_focused());
    assert!(matches!(
        second
            .handle_authorized(
                InteractionTarget::Session(&mut session),
                InteractionEvent::CommitText("blocked".into()),
                Instant::now(),
                |_| true,
            )
            .unwrap(),
        InteractionEffect::Ignored(IgnoreReason::Unfocused)
    ));
    second
        .handle_authorized(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Focus(true),
            Instant::now(),
            |_| true,
        )
        .unwrap();
    assert_eq!(
        output.borrow().as_slice(),
        b"\x1b[I\x1b[O\x1b[I\x1b[O\x1b[I"
    );
}

#[test]
fn renewed_lease_requires_focus_and_reports_a_fresh_gain() {
    let (mut session, output) = attached();
    session.feed(b"\x1b[?1004h").unwrap();
    let mut registry =
        crate::attachment::AttachmentRegistry::<(), ()>::new(NonZeroUsize::new(1).unwrap());
    registry.insert(session.id(), ());
    let attachment = registry.attach(session.id()).unwrap();
    let first = registry.claim_writer(&attachment).unwrap();
    let mut controller = InteractionController::for_session(&session);
    let now = Instant::now();
    controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Focus(true),
            now,
            &registry,
            &first,
        )
        .unwrap();
    registry.revoke_writer(session.id()).unwrap();
    let second = registry.claim_writer(&attachment).unwrap();
    output.borrow_mut().clear();
    assert!(matches!(
        controller
            .handle_with_lease(
                InteractionTarget::Session(&mut session),
                InteractionEvent::CommitText("blocked".into()),
                now,
                &registry,
                &second,
            )
            .unwrap(),
        InteractionEffect::Ignored(IgnoreReason::Unfocused)
    ));
    assert_eq!(output.borrow().as_slice(), b"\x1b[O");
    controller
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Focus(true),
            now,
            &registry,
            &second,
        )
        .unwrap();
    assert_eq!(output.borrow().as_slice(), b"\x1b[O\x1b[I");
}

#[test]
fn stale_revoked_selection_cancellation_cannot_release_the_new_drag() {
    let (mut session, _) = attached();
    session.feed(b"alpha beta gamma").unwrap();
    let mut registry =
        crate::attachment::AttachmentRegistry::<(), ()>::new(NonZeroUsize::new(2).unwrap());
    registry.insert(session.id(), ());
    let attachment = registry.attach(session.id()).unwrap();
    let first = registry.claim_writer(&attachment).unwrap();
    let mut old = InteractionController::for_session(&session);
    let mut new = InteractionController::for_session(&session);
    let now = Instant::now();
    let press = PointerEvent {
        force_selection: true,
        click_count: 2,
        ..pointer(PointerAction::Press(MouseButton::Left), 0, 0)
    };
    old.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Pointer(press),
        now,
        &registry,
        &first,
    )
    .unwrap();
    registry.revoke_writer(session.id()).unwrap();
    let second = registry.claim_writer(&attachment).unwrap();
    new.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Pointer(press),
        now,
        &registry,
        &second,
    )
    .unwrap();
    old.handle_with_lease(
        InteractionTarget::Session(&mut session),
        InteractionEvent::Cancel,
        now,
        &registry,
        &first,
    )
    .unwrap();
    let effect = new
        .handle_with_lease(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Pointer(pointer(PointerAction::Move, 9, 0)),
            now,
            &registry,
            &second,
        )
        .unwrap();
    assert!(matches!(effect, InteractionEffect::SelectionChanged(text) if text == "alpha beta"));
}

#[test]
fn stale_view_controller_cannot_cancel_or_extend_another_controllers_drag() {
    let (mut session, _) = attached();
    session.feed(b"alpha beta gamma").unwrap();
    let mut view = session.view().unwrap();
    let mut old = InteractionController::for_view(&view);
    let mut new = InteractionController::for_view(&view);
    let now = Instant::now();
    let press = PointerEvent {
        click_count: 2,
        ..pointer(PointerAction::Press(MouseButton::Left), 0, 0)
    };
    for controller in [&mut old, &mut new] {
        controller
            .handle(
                InteractionTarget::View(&mut view),
                InteractionEvent::Pointer(press),
                now,
            )
            .unwrap();
    }
    assert!(matches!(
        old.handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Pointer(pointer(PointerAction::Move, 14, 0)),
            now,
        )
        .unwrap(),
        InteractionEffect::Ignored(IgnoreReason::NoCapture)
    ));
    old.handle(
        InteractionTarget::View(&mut view),
        InteractionEvent::Cancel,
        now,
    )
    .unwrap();
    assert!(matches!(new.handle(
        InteractionTarget::View(&mut view),
        InteractionEvent::Pointer(pointer(PointerAction::Move, 8, 0)),
        now,
    ).unwrap(), InteractionEffect::SelectionChanged(text) if text == "alpha beta"));
}
