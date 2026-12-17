use super::*;

fn axes(horizontal: f64, vertical: f64) -> ScrollAxesEvent {
    ScrollAxesEvent {
        horizontal,
        vertical,
        column: 0,
        row: 0,
        modifiers: 0,
        force_local: false,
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

#[test]
fn fractional_axes_accumulate_independently_and_route_native_modifiers() {
    let (mut session, output) = attached();
    session.feed(b"\x1b[?1000h\x1b[?1006h").unwrap();
    let mut controller = owned(&mut session);
    for _ in 0..3 {
        assert!(matches!(
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::ScrollAxes(axes(-0.25, 0.25))
            ),
            InteractionEffect::None
        ));
    }
    assert!(output.borrow().is_empty());
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(axes(-0.25, 0.25)),
    );
    assert_eq!(output.borrow().as_slice(), b"\x1b[<66;1;1M\x1b[<65;1;1M");
    output.borrow_mut().clear();
    let mut modified = axes(1.0, -1.0);
    modified.modifiers = 7;
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(modified),
    );
    assert_eq!(output.borrow().as_slice(), b"\x1b[<95;1;1M\x1b[<92;1;1M");
    output.borrow_mut().clear();
    let mut press = pointer(PointerAction::Press(MouseButton::Left), 0, 0);
    press.modifiers = 7;
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Pointer(press),
    );
    assert_eq!(output.borrow().as_slice(), b"\x1b[<28;1;1M");
}

#[test]
fn fractions_do_not_cross_local_application_modifier_or_authority_routes() {
    let (mut session, output) = attached();
    session
        .feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive")
        .unwrap();
    let mut controller = owned(&mut session);
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(axes(0.0, -0.5)),
    );
    assert_eq!(session.info().viewport_offset, 0);
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(axes(0.0, -0.5)),
    );
    assert_eq!(session.info().viewport_offset, 1);
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(axes(1.0, 0.0)),
    );
    assert_eq!(session.info().viewport_offset, 1);
    session.feed(b"\x1b[?1000h\x1b[?1006h").unwrap();
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(axes(0.0, -0.75)),
    );
    let mut modified = axes(0.0, -0.5);
    modified.modifiers = 2;
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(modified),
    );
    assert!(output.borrow().is_empty());
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Focus(false),
    );
    dispatch(&mut controller, &mut session, InteractionEvent::Focus(true));
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(modified),
    );
    assert!(output.borrow().is_empty());
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(modified),
    );
    assert_eq!(output.borrow().as_slice(), b"\x1b[<80;1;1M");
    output.borrow_mut().clear();
    for bad in [f64::NAN, f64::INFINITY, 256.1, -256.1] {
        assert!(
            controller
                .handle(
                    InteractionTarget::Session(&mut session),
                    InteractionEvent::ScrollAxes(axes(bad, 1.0)),
                    Instant::now()
                )
                .is_err()
        );
    }
    assert!(output.borrow().is_empty());
}

#[test]
fn alternate_scroll_routes_both_axes_and_preserves_control_modifier() {
    let (mut session, output) = attached();
    session.feed(b"\x1b[?1049h\x1b[?1007h").unwrap();
    let mut controller = owned(&mut session);
    let mut scroll = axes(-0.5, 0.5);
    scroll.modifiers = 2;
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(scroll),
    );
    assert!(output.borrow().is_empty());
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::ScrollAxes(scroll),
    );
    assert_eq!(output.borrow().as_slice(), b"\x1b[1;5D\x1b[1;5B");
}

#[test]
fn extra_buttons_keep_capture_and_cancel_releases_only_held_buttons() {
    let (mut session, output) = attached();
    session.feed(b"\x1b[?1002h\x1b[?1006h").unwrap();
    let mut controller = owned(&mut session);
    for action in [
        PointerAction::Press(MouseButton::Eight),
        PointerAction::Press(MouseButton::Nine),
        PointerAction::Release(MouseButton::Eight),
        PointerAction::Move,
    ] {
        let column = if matches!(action, PointerAction::Move) {
            2
        } else {
            1
        };
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::Pointer(pointer(action, column, 0)),
        );
    }
    assert_eq!(
        output.borrow().as_slice(),
        b"\x1b[<128;2;1M\x1b[<129;2;1M\x1b[<128;2;1m\x1b[<161;3;1M"
    );
    output.borrow_mut().clear();
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::Pointer(pointer(PointerAction::Release(MouseButton::Left), 1, 0))
        ),
        InteractionEffect::Ignored(IgnoreReason::NoCapture)
    ));
    dispatch(&mut controller, &mut session, InteractionEvent::Cancel);
    dispatch(&mut controller, &mut session, InteractionEvent::Cancel);
    assert_eq!(output.borrow().as_slice(), b"\x1b[<129;3;1m");
    assert!(controller.next_deadline().is_none());
}

#[test]
fn focus_and_authority_cleanup_release_held_keys_once_and_cancel_ime() {
    let (mut session, output) = attached();
    session.feed(b"\x1b[>3u\x1b[?1004h").unwrap();
    let mut controller = owned(&mut session);
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Keyboard(key(KeyAction::Press)),
    );
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Keyboard(key(KeyAction::Repeat)),
    );
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Preedit("composition".into()),
    );
    output.borrow_mut().clear();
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
    assert_eq!(output.borrow().as_slice(), b"\x1b[97;1:3u\x1b[O");
    assert_eq!(session.frame().unwrap().preedit, "");
    dispatch(&mut controller, &mut session, InteractionEvent::Focus(true));
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Keyboard(key(KeyAction::Press)),
    );
    output.borrow_mut().clear();
    controller
        .set_input_ownership(
            InteractionTarget::Session(&mut session),
            InputOwnership::ReadOnly,
        )
        .unwrap();
    assert_eq!(output.borrow().as_slice(), b"\x1b[97;1:3u\x1b[O");
    assert!(!controller.is_focused());
    assert!(matches!(
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::Keyboard(key(KeyAction::Repeat))
        ),
        InteractionEffect::Ignored(IgnoreReason::ReadOnly)
    ));
}

#[test]
fn explicit_release_and_stale_authority_cannot_release_new_writer_keys_or_ime() {
    let (mut session, output) = attached();
    session.feed(b"\x1b[>3u").unwrap();
    let mut first = owned(&mut session);
    dispatch(
        &mut first,
        &mut session,
        InteractionEvent::Keyboard(key(KeyAction::Press)),
    );
    dispatch(
        &mut first,
        &mut session,
        InteractionEvent::Keyboard(key(KeyAction::Release)),
    );
    output.borrow_mut().clear();
    dispatch(&mut first, &mut session, InteractionEvent::Cancel);
    assert!(output.borrow().is_empty());
    dispatch(
        &mut first,
        &mut session,
        InteractionEvent::Keyboard(key(KeyAction::Press)),
    );
    let mut second = owned(&mut session);
    dispatch(
        &mut second,
        &mut session,
        InteractionEvent::Keyboard(key(KeyAction::Press)),
    );
    dispatch(
        &mut second,
        &mut session,
        InteractionEvent::Preedit("new writer".into()),
    );
    output.borrow_mut().clear();
    first
        .handle_authorized(
            InteractionTarget::Session(&mut session),
            InteractionEvent::Cancel,
            Instant::now(),
            |_| false,
        )
        .unwrap();
    assert!(output.borrow().is_empty());
    assert_eq!(session.frame().unwrap().preedit, "new writer");
    dispatch(&mut second, &mut session, InteractionEvent::Cancel);
    assert_eq!(output.borrow().as_slice(), b"\x1b[97;1:3u");
    assert_eq!(session.frame().unwrap().preedit, "");
}

#[test]
fn keyboard_modifier_and_consumed_modifier_metadata_reach_native_encoding() {
    let (mut routed, routed_output) = attached();
    let (mut direct, direct_output) = attached();
    for session in [&mut routed, &mut direct] {
        session.feed(b"\x1b[>31u").unwrap();
    }
    let mut controller = owned(&mut routed);
    let input = KeyInput {
        modifiers: 7,
        consumed_modifiers: 1,
        text: "A".into(),
        ..key(KeyAction::Press)
    };
    direct.keyboard(input.clone()).unwrap();
    dispatch(
        &mut controller,
        &mut routed,
        InteractionEvent::Keyboard(input),
    );
    assert!(!direct_output.borrow().is_empty());
    assert_eq!(
        routed_output.borrow().as_slice(),
        direct_output.borrow().as_slice()
    );
}

#[test]
fn noncommitting_key_events_do_not_lose_preedit_cleanup() {
    let (mut session, output) = attached();
    let mut controller = owned(&mut session);
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Preedit("candidate".into()),
    );
    let release = KeyInput {
        physical_key: PhysicalKey::ArrowUp,
        ..key(KeyAction::Release)
    };
    dispatch(
        &mut controller,
        &mut session,
        InteractionEvent::Keyboard(release),
    );
    assert_eq!(session.frame().unwrap().preedit, "candidate");
    dispatch(&mut controller, &mut session, InteractionEvent::Cancel);
    assert_eq!(session.frame().unwrap().preedit, "");
    assert!(output.borrow().is_empty());
}
