use super::*;

#[derive(Clone, Copy)]
enum Reject {
    Write,
    Flush,
}

#[derive(Default)]
struct Rejection {
    attempts: Vec<Vec<u8>>,
    next: Option<Reject>,
}

struct RejectingTransport(Rc<RefCell<Rejection>>);

impl Write for RejectingTransport {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut state = self.0.borrow_mut();
        state.attempts.push(bytes.to_vec());
        if matches!(state.next, Some(Reject::Write)) {
            state.next = None;
            return Err(io::Error::other("rejected input"));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self.0.borrow_mut();
        if matches!(state.next, Some(Reject::Flush)) {
            state.next = None;
            return Err(io::Error::other("uncertain input delivery"));
        }
        Ok(())
    }
}

impl HostTransport for RejectingTransport {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}

fn rejecting() -> (Session, Rc<RefCell<Rejection>>) {
    let state = Rc::new(RefCell::new(Rejection::default()));
    let mut session =
        Session::attach(SessionOptions::default(), RejectingTransport(state.clone())).unwrap();
    session
        .feed(b"\x1b[>3u\x1b[?1002h\x1b[?1006h\x1b[?1004h")
        .unwrap();
    (session, state)
}

fn reject(state: &RefCell<Rejection>, mode: Reject) {
    let mut state = state.borrow_mut();
    state.attempts.clear();
    state.next = Some(mode);
}

#[test]
fn failed_focus_reports_do_not_grant_focus_or_retry_a_lost_report() {
    for mode in [Reject::Write, Reject::Flush] {
        let (mut session, state) = rejecting();
        let mut controller = InteractionController::for_session(&session);
        controller
            .set_input_ownership(
                InteractionTarget::Session(&mut session),
                InputOwnership::Owned,
            )
            .unwrap();
        reject(&state, mode);
        assert!(
            controller
                .handle(
                    InteractionTarget::Session(&mut session),
                    InteractionEvent::Focus(true),
                    Instant::now(),
                )
                .is_err()
        );
        assert!(!controller.is_focused());
        assert!(matches!(
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::CommitText("blocked".into())
            ),
            InteractionEffect::Ignored(IgnoreReason::Unfocused)
        ));
        dispatch(&mut controller, &mut session, InteractionEvent::Focus(true));
        reject(&state, mode);
        assert!(
            controller
                .handle(
                    InteractionTarget::Session(&mut session),
                    InteractionEvent::Focus(false),
                    Instant::now(),
                )
                .is_err()
        );
        assert!(!controller.is_focused());
        dispatch(
            &mut controller,
            &mut session,
            InteractionEvent::Focus(false),
        );
        assert_eq!(state.borrow().attempts, [b"\x1b[O".to_vec()]);
    }
}

#[test]
fn failed_revocation_still_revokes_input_and_cancels_all_pending_state() {
    for mode in [Reject::Write, Reject::Flush] {
        for release in 0..3 {
            let (mut session, state) = rejecting();
            let mut controller = owned(&mut session);
            match release {
                0 => {
                    dispatch(
                        &mut controller,
                        &mut session,
                        InteractionEvent::Keyboard(key(KeyAction::Press)),
                    );
                }
                1 => {
                    dispatch(
                        &mut controller,
                        &mut session,
                        InteractionEvent::Pointer(pointer(
                            PointerAction::Press(MouseButton::Left),
                            0,
                            0,
                        )),
                    );
                }
                _ => {}
            }
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::Preedit("composition".into()),
            );
            let InteractionEffect::ReadClipboard(token) = dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::RequestPaste,
            ) else {
                panic!("clipboard request");
            };
            reject(&state, mode);
            assert!(
                controller
                    .set_input_ownership(
                        InteractionTarget::Session(&mut session),
                        InputOwnership::ReadOnly,
                    )
                    .is_err()
            );
            assert_eq!(controller.input_ownership(), InputOwnership::ReadOnly);
            assert!(!controller.is_focused());
            assert_eq!(session.frame().unwrap().preedit, "");
            assert!(controller.next_deadline().is_none());
            let attempts = state.borrow().attempts.clone();
            dispatch(&mut controller, &mut session, InteractionEvent::Cancel);
            assert!(matches!(
                dispatch(
                    &mut controller,
                    &mut session,
                    InteractionEvent::CommitText("blocked".into())
                ),
                InteractionEffect::Ignored(IgnoreReason::ReadOnly)
            ));
            assert_eq!(state.borrow().attempts, attempts);
            controller
                .set_input_ownership(
                    InteractionTarget::Session(&mut session),
                    InputOwnership::Owned,
                )
                .unwrap();
            dispatch(&mut controller, &mut session, InteractionEvent::Focus(true));
            assert!(matches!(
                dispatch(
                    &mut controller,
                    &mut session,
                    InteractionEvent::ProvidePaste {
                        token,
                        bytes: b"stale".to_vec()
                    }
                ),
                InteractionEffect::Ignored(IgnoreReason::StalePaste)
            ));
        }
    }
}

#[test]
fn failed_cleanup_releases_other_inputs_once_and_requires_fresh_focus() {
    for mode in [Reject::Write, Reject::Flush] {
        for cleanup in [
            InteractionEvent::Cancel,
            InteractionEvent::Focus(false),
            InteractionEvent::ClearSelection,
        ] {
            let (mut session, state) = rejecting();
            let mut controller = owned(&mut session);
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::Keyboard(key(KeyAction::Press)),
            );
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::Pointer(pointer(PointerAction::Press(MouseButton::Left), 0, 0)),
            );
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::Preedit("composition".into()),
            );
            reject(&state, mode);
            assert!(
                controller
                    .handle(
                        InteractionTarget::Session(&mut session),
                        cleanup,
                        Instant::now()
                    )
                    .is_err()
            );
            assert!(!controller.is_focused());
            assert_eq!(session.frame().unwrap().preedit, "");
            let attempts = state.borrow().attempts.clone();
            for release in [b"\x1b[97;1:3u".as_slice(), b"\x1b[<0;1;1m".as_slice()] {
                assert_eq!(
                    attempts
                        .iter()
                        .filter(|bytes| bytes.as_slice() == release)
                        .count(),
                    1
                );
            }
            dispatch(&mut controller, &mut session, InteractionEvent::Cancel);
            assert!(matches!(
                dispatch(
                    &mut controller,
                    &mut session,
                    InteractionEvent::Keyboard(key(KeyAction::Repeat))
                ),
                InteractionEffect::Ignored(IgnoreReason::Unfocused)
            ));
            assert_eq!(state.borrow().attempts, attempts);
        }
    }
}

#[test]
fn failed_explicit_releases_never_replay_or_cancel_a_new_owners_stream() {
    for mode in [Reject::Write, Reject::Flush] {
        for mouse in [false, true] {
            let (mut session, state) = rejecting();
            let mut old = owned(&mut session);
            let event = |action| {
                if mouse {
                    InteractionEvent::Pointer(pointer(
                        if action {
                            PointerAction::Press(MouseButton::Left)
                        } else {
                            PointerAction::Release(MouseButton::Left)
                        },
                        0,
                        0,
                    ))
                } else {
                    InteractionEvent::Keyboard(key(if action {
                        KeyAction::Press
                    } else {
                        KeyAction::Release
                    }))
                }
            };
            dispatch(&mut old, &mut session, event(true));
            reject(&state, mode);
            assert!(
                old.handle(
                    InteractionTarget::Session(&mut session),
                    event(false),
                    Instant::now()
                )
                .is_err()
            );
            assert!(!old.is_focused());
            let release = if mouse {
                b"\x1b[<0;1;1m".as_slice()
            } else {
                b"\x1b[97;1:3u".as_slice()
            };
            assert_eq!(
                state
                    .borrow()
                    .attempts
                    .iter()
                    .filter(|bytes| bytes.as_slice() == release)
                    .count(),
                1
            );
            let mut new = owned(&mut session);
            dispatch(&mut new, &mut session, event(true));
            dispatch(
                &mut new,
                &mut session,
                InteractionEvent::Preedit("new owner".into()),
            );
            state.borrow_mut().attempts.clear();
            dispatch(&mut old, &mut session, InteractionEvent::Cancel);
            assert!(state.borrow().attempts.is_empty());
            assert_eq!(session.frame().unwrap().preedit, "new owner");
            dispatch(&mut new, &mut session, InteractionEvent::Cancel);
            assert_eq!(state.borrow().attempts, [release.to_vec()]);
        }
    }
}

#[test]
fn denied_authority_and_revoked_lease_clear_focus_even_when_release_fails() {
    use crate::attachment::AttachmentRegistry;
    for lease_dispatch in [false, true] {
        let (mut session, state) = rejecting();
        let mut registry = AttachmentRegistry::<(), ()>::new(NonZeroUsize::new(1).unwrap());
        registry.insert(session.id(), ());
        let attachment = registry.attach(session.id()).unwrap();
        let lease = registry.claim_writer(&attachment).unwrap();
        let mut controller = InteractionController::for_session(&session);
        if lease_dispatch {
            controller
                .handle_with_lease(
                    InteractionTarget::Session(&mut session),
                    InteractionEvent::Focus(true),
                    Instant::now(),
                    &registry,
                    &lease,
                )
                .unwrap();
            controller
                .handle_with_lease(
                    InteractionTarget::Session(&mut session),
                    InteractionEvent::Keyboard(key(KeyAction::Press)),
                    Instant::now(),
                    &registry,
                    &lease,
                )
                .unwrap();
            registry.revoke_writer(session.id()).unwrap();
        } else {
            controller = owned(&mut session);
            dispatch(
                &mut controller,
                &mut session,
                InteractionEvent::Keyboard(key(KeyAction::Press)),
            );
        }
        reject(&state, Reject::Flush);
        let result = if lease_dispatch {
            controller.handle_with_lease(
                InteractionTarget::Session(&mut session),
                InteractionEvent::Cancel,
                Instant::now(),
                &registry,
                &lease,
            )
        } else {
            controller.handle_authorized(
                InteractionTarget::Session(&mut session),
                InteractionEvent::Cancel,
                Instant::now(),
                |_| false,
            )
        };
        assert!(result.is_err());
        assert!(!controller.is_focused());
        let attempts = state.borrow().attempts.clone();
        dispatch(&mut controller, &mut session, InteractionEvent::Cancel);
        assert_eq!(state.borrow().attempts, attempts);
    }
}
