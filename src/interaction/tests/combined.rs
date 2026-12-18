use super::*;

fn combined(
    controller: &mut InteractionController,
    session: &mut Session,
    view: &mut View,
    event: InteractionEvent,
) -> InteractionEffect {
    controller
        .handle(
            InteractionTarget::session_view(session, view).unwrap(),
            event,
            Instant::now(),
        )
        .unwrap()
}

fn owned_view(session: &mut Session, view: &mut View) -> InteractionController {
    let mut controller = InteractionController::for_view(view);
    controller
        .set_input_ownership(
            InteractionTarget::session_view(session, view).unwrap(),
            InputOwnership::Owned,
        )
        .unwrap();
    combined(
        &mut controller,
        session,
        view,
        InteractionEvent::Focus(true),
    );
    controller
}

#[test]
fn owned_combined_target_rejects_writerless_focus_before_mutation() {
    let (mut session, output) = attached();
    session.feed(b"\x1b[?1004h").unwrap();
    let mut view = session.view().unwrap();
    let mut controller = InteractionController::for_view(&view);
    controller
        .set_input_ownership(
            InteractionTarget::session_view(&mut session, &mut view).unwrap(),
            InputOwnership::Owned,
        )
        .unwrap();
    assert!(
        controller
            .handle(
                InteractionTarget::View(&mut view),
                InteractionEvent::Focus(true),
                Instant::now(),
            )
            .is_err()
    );
    assert_eq!(controller.input_ownership(), InputOwnership::Owned);
    assert!(!controller.is_focused());
    assert!(output.borrow().is_empty());
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::Focus(true),
    );
    assert!(
        controller
            .set_input_ownership(InteractionTarget::View(&mut view), InputOwnership::ReadOnly,)
            .is_err()
    );
    assert_eq!(controller.input_ownership(), InputOwnership::Owned);
    assert!(controller.is_focused());
    controller
        .set_input_ownership(
            InteractionTarget::session_view(&mut session, &mut view).unwrap(),
            InputOwnership::ReadOnly,
        )
        .unwrap();
    controller
        .handle(
            InteractionTarget::View(&mut view),
            InteractionEvent::Focus(true),
            Instant::now(),
        )
        .unwrap();
    assert!(controller.is_focused());
    assert_eq!(output.borrow().as_slice(), b"\x1b[I\x1b[O");
}

#[test]
fn writerless_dispatch_preserves_combined_input_until_source_cancellation() {
    let (mut session, output) = attached();
    session
        .feed(b"\x1b[>3u\x1b[?1002h\x1b[?1006h\x1b[?1004h")
        .unwrap();
    let mut view = session.view().unwrap();
    let mut controller = owned_view(&mut session, &mut view);
    for event in [
        InteractionEvent::Keyboard(key(KeyAction::Press)),
        InteractionEvent::Pointer(pointer(PointerAction::Press(MouseButton::Left), 0, 0)),
        InteractionEvent::Preedit("pending".into()),
    ] {
        combined(&mut controller, &mut session, &mut view, event);
    }
    let InteractionEffect::ReadClipboard(token) = combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::RequestPaste,
    ) else {
        panic!()
    };
    output.borrow_mut().clear();
    for event in [
        InteractionEvent::Focus(true),
        InteractionEvent::Focus(false),
        InteractionEvent::Cancel,
        InteractionEvent::ClearSelection,
        InteractionEvent::Keyboard(key(KeyAction::Release)),
        InteractionEvent::Preedit("replacement".into()),
        InteractionEvent::ProvidePaste {
            token,
            bytes: b"rejected".to_vec(),
        },
        InteractionEvent::DecidePaste {
            token,
            accept: true,
        },
    ] {
        assert!(
            controller
                .handle(InteractionTarget::View(&mut view), event, Instant::now())
                .is_err()
        );
    }
    assert_eq!(controller.input_ownership(), InputOwnership::Owned);
    assert!(controller.is_focused());
    assert_eq!(session.frame().unwrap().preedit, "pending");
    assert!(output.borrow().is_empty());
    assert!(matches!(
        combined(
            &mut controller,
            &mut session,
            &mut view,
            InteractionEvent::ProvidePaste {
                token,
                bytes: b"retained".to_vec(),
            },
        ),
        InteractionEffect::ReviewPaste { byte_len: 8, .. }
    ));
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::Focus(false),
    );
    assert_eq!(
        output.borrow().as_slice(),
        b"\x1b[97;1:3u\x1b[<0;1;1m\x1b[O"
    );
    assert_eq!(session.frame().unwrap().preedit, "");
    assert!(!controller.is_focused());
}

#[test]
fn temporary_combined_authority_requires_writer_until_focus_cancellation() {
    use crate::attachment::AttachmentRegistry;

    for leased in [false, true] {
        let (mut session, output) = attached();
        session.feed(b"\x1b[?1004h").unwrap();
        let mut view = session.view().unwrap();
        let mut controller = InteractionController::for_view(&view);
        let mut registry = AttachmentRegistry::<(), ()>::new(NonZeroUsize::new(1).unwrap());
        registry.insert(session.id(), ());
        let attachment = registry.attach(session.id()).unwrap();
        let lease = registry.claim_writer(&attachment).unwrap();
        let target = InteractionTarget::session_view(&mut session, &mut view).unwrap();
        if leased {
            controller.handle_with_lease(
                target,
                InteractionEvent::Focus(true),
                Instant::now(),
                &registry,
                &lease,
            )
        } else {
            controller.handle_authorized(
                target,
                InteractionEvent::Focus(true),
                Instant::now(),
                |_| true,
            )
        }
        .unwrap();
        assert_eq!(controller.input_ownership(), InputOwnership::ReadOnly);
        assert!(
            controller
                .handle(
                    InteractionTarget::View(&mut view),
                    InteractionEvent::Focus(false),
                    Instant::now(),
                )
                .is_err()
        );
        assert!(
            controller
                .handle_authorized(
                    InteractionTarget::View(&mut view),
                    InteractionEvent::Cancel,
                    Instant::now(),
                    |_| panic!("writerless dispatch must not evaluate authority"),
                )
                .is_err()
        );
        assert!(
            controller
                .handle_with_lease(
                    InteractionTarget::View(&mut view),
                    InteractionEvent::Cancel,
                    Instant::now(),
                    &registry,
                    &lease,
                )
                .is_err()
        );
        assert!(controller.is_focused());
        assert_eq!(output.borrow().as_slice(), b"\x1b[I");
        if leased {
            registry.revoke_writer(session.id()).unwrap();
        }
        let target = InteractionTarget::session_view(&mut session, &mut view).unwrap();
        if leased {
            controller.handle_with_lease(
                target,
                InteractionEvent::Cancel,
                Instant::now(),
                &registry,
                &lease,
            )
        } else {
            controller
                .handle_authorized(target, InteractionEvent::Cancel, Instant::now(), |_| false)
        }
        .unwrap();
        assert!(!controller.is_focused());
        assert_eq!(output.borrow().as_slice(), b"\x1b[I\x1b[O");
        controller
            .handle(
                InteractionTarget::View(&mut view),
                InteractionEvent::Focus(true),
                Instant::now(),
            )
            .unwrap();
        assert!(controller.is_focused());
    }
}

#[test]
fn combined_target_keeps_observer_actions_local_and_writes_to_source() {
    let (mut session, output) = attached();
    session.feed(b"alpha beta\x1b[?1000h\x1b[?1006h").unwrap();
    let mut view = session.view().unwrap();
    let mut controller = owned_view(&mut session, &mut view);
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::CommitText("z".into()),
    );
    assert_eq!(output.borrow().as_slice(), b"z");
    output.borrow_mut().clear();

    let press = PointerEvent {
        force_selection: true,
        click_count: 2,
        ..pointer(PointerAction::Press(MouseButton::Left), 0, 0)
    };
    assert!(matches!(
        combined(&mut controller, &mut session, &mut view, InteractionEvent::Pointer(press)),
        InteractionEffect::SelectionChanged(text) if text == "alpha"
    ));
    assert!(matches!(
        combined(&mut controller, &mut session, &mut view, InteractionEvent::Copy),
        InteractionEffect::WriteClipboard(text) if text == "alpha"
    ));
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::Cancel,
    );
    assert!(matches!(
        combined(&mut controller, &mut session, &mut view, InteractionEvent::Search("beta".into())),
        InteractionEffect::SearchChanged(result) if result.total_matches == 1
    ));
    assert!(session.selection_text().unwrap().is_empty());
    session.feed(b"\r\n1\r\n2\r\n3\r\n4\r\n5").unwrap();
    assert!(matches!(
        combined(
            &mut controller,
            &mut session,
            &mut view,
            InteractionEvent::Scroll(ScrollEvent {
                delta: -2,
                column: 0,
                row: 0,
                modifiers: 0,
                force_local: true,
            })
        ),
        InteractionEffect::Scrolled
    ));
    assert!(view.viewport_offset().unwrap() > 0);
    assert_eq!(session.info().viewport_offset, 0);
    assert!(output.borrow().is_empty());
}

#[test]
fn wrong_source_revokes_pending_combined_input_without_touching_either_writer() {
    let (mut session, output) = attached();
    let (mut other, other_output) = attached();
    let mut view = session.view().unwrap();
    let mut controller = owned_view(&mut session, &mut view);
    let InteractionEffect::ReadClipboard(token) = combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::RequestPaste,
    ) else {
        panic!()
    };
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::ProvidePaste {
            token,
            bytes: b"not approved".to_vec(),
        },
    );
    assert!(InteractionTarget::session_view(&mut other, &mut view).is_err());
    assert!(
        controller
            .handle(
                InteractionTarget::SessionView {
                    session: &mut other,
                    view: &mut view
                },
                InteractionEvent::DecidePaste {
                    token,
                    accept: true
                },
                Instant::now(),
            )
            .is_err()
    );
    assert_eq!(controller.input_ownership(), InputOwnership::ReadOnly);
    assert!(!controller.is_focused());
    controller
        .set_input_ownership(
            InteractionTarget::session_view(&mut session, &mut view).unwrap(),
            InputOwnership::Owned,
        )
        .unwrap();
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::Focus(true),
    );
    assert!(matches!(
        combined(
            &mut controller,
            &mut session,
            &mut view,
            InteractionEvent::DecidePaste {
                token,
                accept: true,
            }
        ),
        InteractionEffect::Ignored(IgnoreReason::StalePaste)
    ));
    assert!(output.borrow().is_empty());
    assert!(other_output.borrow().is_empty());
}

#[test]
fn combined_paste_approval_rechecks_source_modes_and_requires_fresh_review() {
    let (mut session, output) = attached();
    let mut view = session.view().unwrap();
    let mut controller = owned_view(&mut session, &mut view);
    let InteractionEffect::ReadClipboard(first) = combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::RequestPaste,
    ) else {
        panic!()
    };
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::ProvidePaste {
            token: first,
            bytes: b"one\ntwo".to_vec(),
        },
    );
    session.feed(b"\x1b[?2004h").unwrap();
    let InteractionEffect::ReviewPaste {
        token: second,
        bracketed: true,
        ..
    } = combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::DecidePaste {
            token: first,
            accept: true,
        },
    )
    else {
        panic!()
    };
    assert_ne!(first, second);
    assert!(output.borrow().is_empty());
    assert!(matches!(
        combined(
            &mut controller,
            &mut session,
            &mut view,
            InteractionEvent::DecidePaste {
                token: first,
                accept: true,
            }
        ),
        InteractionEffect::Ignored(IgnoreReason::StalePaste)
    ));
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::DecidePaste {
            token: second,
            accept: true,
        },
    );
    assert_eq!(output.borrow().as_slice(), b"\x1b[200~one\ntwo\x1b[201~");
}

fn remote(
    controller: &mut InteractionController,
    view: &mut View,
    state: &mut RemoteInteractionState,
    event: InteractionEvent,
) -> RemoteInteractionResult {
    controller
        .handle_remote(view, state, event, Instant::now())
        .unwrap()
}

#[test]
fn remote_interaction_keeps_replica_read_only_and_carries_reviewed_paste_mode() {
    let (mut replica, output) = attached();
    replica.feed(b"alpha beta").unwrap();
    let mut view = replica.view().unwrap();
    let mut state =
        RemoteInteractionState::new(&view, replica.input_modes().unwrap(), 30, 3).unwrap();
    state
        .update(replica.input_modes().unwrap(), 30, 3, true, Some(1))
        .unwrap();
    let mut controller = InteractionController::for_view(&view);
    let focused = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Focus(true),
    );
    assert!(matches!(
        focused.intents.as_slice(),
        [RemoteInteractionIntent::Focus(true)]
    ));
    let committed = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::CommitText("hello".into()),
    );
    assert!(
        matches!(committed.intents.as_slice(), [RemoteInteractionIntent::CommitText(text)] if text == "hello")
    );
    remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Preedit("compose".into()),
    );
    assert_eq!(state.preedit(), "compose");
    assert!(
        controller
            .handle(
                InteractionTarget::View(&mut view),
                InteractionEvent::Focus(false),
                Instant::now(),
            )
            .is_err()
    );
    assert!(controller.is_focused());
    assert_eq!(state.preedit(), "compose");

    let press = PointerEvent {
        click_count: 2,
        ..pointer(PointerAction::Press(MouseButton::Left), 0, 0)
    };
    let selected = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Pointer(press),
    );
    assert!(
        matches!(selected.effect, InteractionEffect::SelectionChanged(text) if text == "alpha")
    );
    assert!(selected.intents.is_empty());
    let copied = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Copy,
    );
    assert!(matches!(copied.effect, InteractionEffect::WriteClipboard(text) if text == "alpha"));
    assert!(replica.selection_text().unwrap().is_empty());

    let InteractionEffect::ReadClipboard(first) = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::RequestPaste,
    )
    .effect
    else {
        panic!()
    };
    let review = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::ProvidePaste {
            token: first,
            bytes: b"one\n\x1b[31m".to_vec(),
        },
    );
    assert!(matches!(review.effect, InteractionEffect::ReviewPaste {
        preview, contains_controls: true, contains_line_breaks: true, bracketed: false, ..
    } if preview == "one\\n\\x1b[31m"));
    assert!(review.intents.is_empty());
    replica.feed(b"\x1b[?2004h").unwrap();
    state
        .update(replica.input_modes().unwrap(), 30, 3, true, Some(1))
        .unwrap();
    let recheck = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::DecidePaste {
            token: first,
            accept: true,
        },
    );
    let InteractionEffect::ReviewPaste {
        token: second,
        bracketed: true,
        ..
    } = recheck.effect
    else {
        panic!()
    };
    assert_ne!(first, second);
    assert!(recheck.intents.is_empty());
    let accepted = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::DecidePaste {
            token: second,
            accept: true,
        },
    );
    assert!(
        matches!(accepted.intents.as_slice(), [RemoteInteractionIntent::Paste {
        bytes, bracketed: true,
    }] if bytes == b"one\n\x1b[31m")
    );
    assert!(state.preedit().is_empty());
    assert!(output.borrow().is_empty());
}

#[test]
fn remote_authority_changes_cancel_stale_input_but_leave_local_selection_available() {
    let (mut replica, output) = attached();
    replica.feed(b"alpha beta gamma").unwrap();
    let mut view = replica.view().unwrap();
    let modes = replica.input_modes().unwrap();
    let mut state = RemoteInteractionState::new(&view, modes, 30, 3).unwrap();
    state.update(modes, 30, 3, true, Some(7)).unwrap();
    let mut controller = InteractionController::for_view(&view);
    remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Focus(true),
    );
    remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Keyboard(key(KeyAction::Press)),
    );
    remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Preedit("pending".into()),
    );
    let InteractionEffect::ReadClipboard(token) = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::RequestPaste,
    )
    .effect
    else {
        panic!()
    };
    remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::ProvidePaste {
            token,
            bytes: b"old grant".to_vec(),
        },
    );
    state.update(modes, 30, 3, true, None).unwrap();
    assert!(state.preedit().is_empty());
    let denied = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::DecidePaste {
            token,
            accept: true,
        },
    );
    assert!(matches!(
        denied.effect,
        InteractionEffect::Ignored(IgnoreReason::ReadOnly)
    ));
    assert!(denied.intents.is_empty());
    let press = PointerEvent {
        click_count: 2,
        ..pointer(PointerAction::Press(MouseButton::Left), 0, 0)
    };
    remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Pointer(press),
    );
    let drag = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Pointer(pointer(PointerAction::Move, 8, 0)),
    );
    assert!(
        matches!(drag.effect, InteractionEffect::SelectionChanged(text) if text == "alpha beta")
    );
    assert!(drag.intents.is_empty());
    state.update(modes, 30, 3, true, Some(8)).unwrap();
    let unfocused = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::CommitText("blocked".into()),
    );
    assert!(matches!(
        unfocused.effect,
        InteractionEffect::Ignored(IgnoreReason::Unfocused)
    ));
    assert!(unfocused.intents.is_empty());
    remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::Focus(true),
    );
    let stale = remote(
        &mut controller,
        &mut view,
        &mut state,
        InteractionEvent::DecidePaste {
            token,
            accept: true,
        },
    );
    assert!(matches!(
        stale.effect,
        InteractionEffect::Ignored(IgnoreReason::StalePaste)
    ));
    assert!(stale.intents.is_empty());
    let other_view = replica.view().unwrap();
    let mut wrong_state = RemoteInteractionState::new(&other_view, modes, 30, 3).unwrap();
    assert!(
        controller
            .handle_remote(
                &mut view,
                &mut wrong_state,
                InteractionEvent::Copy,
                Instant::now()
            )
            .is_err()
    );
    assert!(!controller.is_focused());
    assert!(output.borrow().is_empty());
}

#[test]
fn invalid_combined_target_defers_releases_until_the_correct_source_returns() {
    let (mut session, output) = attached();
    session.feed(b"\x1b[>3u\x1b[?1004h").unwrap();
    let (mut other, other_output) = attached();
    let mut view = session.view().unwrap();
    let mut controller = owned_view(&mut session, &mut view);
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::Keyboard(key(KeyAction::Press)),
    );
    output.borrow_mut().clear();
    assert!(
        controller
            .handle(
                InteractionTarget::SessionView {
                    session: &mut other,
                    view: &mut view
                },
                InteractionEvent::Cancel,
                Instant::now(),
            )
            .is_err()
    );
    assert!(output.borrow().is_empty());
    assert!(other_output.borrow().is_empty());
    assert!(
        controller
            .handle(
                InteractionTarget::View(&mut view),
                InteractionEvent::Cancel,
                Instant::now(),
            )
            .is_err()
    );
    combined(
        &mut controller,
        &mut session,
        &mut view,
        InteractionEvent::Copy,
    );
    assert_eq!(output.borrow().as_slice(), b"\x1b[97;1:3u\x1b[O");
    assert!(!controller.is_focused());
    assert_eq!(controller.input_ownership(), InputOwnership::ReadOnly);
}
