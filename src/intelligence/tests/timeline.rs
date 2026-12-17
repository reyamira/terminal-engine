use super::*;

#[test]
fn retention_is_opt_in_bounded_and_reports_disabled_intervals() {
    let mut state = Intelligence::default();
    state.apply(Event::Cwd(b"/not-retained"));
    let omitted = state.semantic_timeline(0);
    assert!(!omitted.enabled && omitted.entries.is_empty() && omitted.gap);
    state.set_semantic_timeline_capacity(2);
    let cursor = omitted.next_revision;
    for cwd in [b"/one".as_slice(), b"/two", b"/three"] {
        state.apply(Event::Cwd(cwd));
    }
    let batch = state.semantic_timeline(cursor);
    assert!(batch.enabled && batch.gap);
    assert_eq!(batch.entries.len(), 2);
    assert!(matches!(&batch.entries[0].event, SemanticEvent::Cwd(Some(cwd)) if cwd.text == "/two"));
    assert!(!state.semantic_timeline(batch.oldest_revision - 1).gap);
    let cursor = batch.next_revision;
    state.set_semantic_timeline_capacity(0);
    state.set_semantic_timeline_capacity(usize::MAX);
    assert_eq!(state.semantic_timeline_capacity(), SEMANTIC_TIMELINE_LIMIT);
    let resumed = state.semantic_timeline(cursor);
    assert!(resumed.entries.is_empty() && resumed.gap);
    state.apply(Event::Cwd(b"/after"));
    assert!(!state.semantic_timeline(resumed.next_revision).gap);
}

#[test]
fn bounded_pages_do_not_skip_retained_or_disabled_observations() {
    let mut state = Intelligence::default();
    state.set_semantic_timeline_capacity(8);
    for cwd in [b"/one".as_slice(), b"/two", b"/three"] {
        state.apply(Event::Cwd(cwd));
    }
    let first = state.semantic_timeline_bounded(0, 2);
    assert_eq!(first.entries.len(), 2);
    let second = state.semantic_timeline_bounded(first.next_revision, 2);
    assert!(
        matches!(&second.entries[0].event, SemanticEvent::Cwd(Some(cwd)) if cwd.text == "/three")
    );
    assert_eq!(
        second.next_revision,
        state.semantic_timeline(0).next_revision
    );
    assert!(state.semantic_timeline_bounded(0, 0).entries.is_empty());
    state.set_semantic_timeline_capacity(0);
    state.apply(Event::Cwd(b"/disabled"));
    let omitted = state.semantic_timeline_bounded(second.next_revision, 2);
    assert!(omitted.gap && !omitted.enabled && omitted.entries.is_empty());
    assert_eq!(
        omitted.next_revision,
        state.semantic_timeline(0).next_revision
    );
}

#[test]
fn program_timeline_captures_effective_names_from_live_ancestors() {
    let mut state = Intelligence::default();
    state.set_semantic_timeline_capacity(1);
    fn program<'a>(id: &'a [u8], app: &'a [u8]) -> Event<'a> {
        Event::Program {
            id,
            app,
            state: ProgramState::Working,
            kind: None,
            progress: None,
            title: b"",
            message: b"",
        }
    }
    for (id, app, expected, inherited) in [
        (b"".as_slice(), b"cargo".as_slice(), "cargo", false),
        (b"task", b"", "cargo", true),
        (b"task/build/check", b"", "cargo", true),
        (b"task/build", b"rustc", "rustc", false),
        (b"task/build/check", b"", "rustc", true),
        (b"task/build/check", b"custom", "custom", false),
    ] {
        state.apply(program(id, app));
        let batch = state.semantic_timeline(0);
        let SemanticEvent::Program(captured) = &batch.entries[0].event else {
            panic!("missing program observation");
        };
        assert_eq!(
            (&*captured.app, captured.app_inherited),
            (expected, inherited)
        );
        assert_eq!(
            captured,
            state
                .snapshot()
                .programs
                .iter()
                .find(|item| item.id == captured.id)
                .unwrap()
        );
    }
    state.set_semantic_timeline_capacity(0);
    state.apply(program(b"task/build", b"clang"));
    state.set_semantic_timeline_capacity(1);
    state.apply(program(b"task/build/check", b""));
    let retained = state.semantic_timeline(0);
    assert!(
        matches!(&retained.entries[0].event, SemanticEvent::Program(program)
        if program.app == "clang" && program.app_inherited)
    );
    // Evict all ancestors from current program retention, not just the timeline.
    for index in 0..super::super::program::PROGRAM_LIMIT {
        state.apply(program(format!("other{index}").as_bytes(), b""));
    }
    state.apply(program(b"task/build/check", b""));
    let current = state.semantic_timeline(0);
    assert!(
        matches!(&current.entries[0].event, SemanticEvent::Program(program)
        if program.app.is_empty() && !program.app_inherited)
    );
    assert!(
        matches!(&retained.entries[0].event, SemanticEvent::Program(program)
        if program.app == "clang" && program.app_inherited)
    );
}

#[test]
fn timeline_preserves_identity_provenance_and_transient_command_boundaries() {
    let mut state = Intelligence::default();
    state.set_semantic_timeline_capacity(32);
    state.apply(Event::Context(b"start=remote;type=remote"));
    state.apply(shell(ShellPhase::PromptStart, None));
    state.apply(shell(ShellPhase::OutputStart, None));
    let command = state.active_command().unwrap().id.0;
    state.apply(Event::Cwd(b"/first"));
    state.apply(Event::Cwd(b"/second"));
    state.apply(Event::Notification {
        title: b"notice",
        body: b"first",
    });
    state.apply(Event::Notification {
        title: b"notice",
        body: b"second",
    });
    state.apply(shell(ShellPhase::CommandEnd, Some(7)));
    state.apply(shell(ShellPhase::PromptStart, None));
    state.apply(Event::Exited(0));
    let batch = state.semantic_timeline(0);
    assert!(!batch.gap);
    let completed = batch
        .entries
        .iter()
        .find(|entry| {
            entry
                .command
                .as_ref()
                .is_some_and(|record| record.completion_observed)
        })
        .unwrap();
    assert_eq!(completed.source, IntelligenceSource::ShellIntegration);
    assert_eq!(completed.context_id.as_deref(), Some("remote"));
    let record = completed.command.as_ref().unwrap();
    assert_eq!(
        (record.id, record.start_observed, record.exit_code),
        (command, true, Some(7))
    );
    assert!(record.prompt_id.is_some());
    assert!(batch.entries.iter().any(
        |entry| matches!(&entry.event, SemanticEvent::Cwd(Some(cwd)) if cwd.text == "/first")
    ));
    assert!(batch.entries.iter().any(|entry| matches!(&entry.event, SemanticEvent::Notification(Some(notification)) if notification.body == "first")));
    assert!(matches!(
        batch.entries.last().unwrap().event,
        SemanticEvent::Signal(SignalTransitionKind::Exited(0))
    ));
    let json = serde_json::to_value(&batch).unwrap();
    assert_eq!(json["entries"][0]["source"], "execution_context");
}

#[test]
fn timeline_never_upgrades_missing_command_start_or_end_to_completion() {
    let mut state = Intelligence::default();
    state.set_semantic_timeline_capacity(8);
    state.apply(shell(ShellPhase::CommandEnd, None));
    let first = state
        .semantic_timeline(0)
        .entries
        .pop()
        .unwrap()
        .command
        .unwrap();
    assert!(!first.start_observed && first.completion_observed);
    state.apply(shell(ShellPhase::OutputStart, None));
    state.apply(Event::Exited(0));
    let last = state
        .semantic_timeline(0)
        .entries
        .pop()
        .unwrap()
        .command
        .unwrap();
    assert!(last.start_observed && !last.completion_observed);
    assert_eq!(last.exit_code, None);
}

#[cfg(feature = "session")]
#[test]
fn application_state_uses_native_modes_not_visible_text() {
    let mut session = replay();
    session.set_semantic_timeline_capacity(16);
    session.feed(b"vim ready").unwrap();
    let initial = session.semantic_timeline(0);
    assert!(initial.entries.iter().any(|entry| matches!(
        entry.event,
        SemanticEvent::InteractiveApplication(InteractiveApplicationState {
            alternate_screen: false,
            mouse_tracking: false,
            ..
        })
    )));
    let cursor = initial.next_revision;
    session.feed(b"\x1b[?1049h\x1b[?1003h\x1b[?2004h").unwrap();
    let batch = session.semantic_timeline(cursor);
    assert_eq!(batch.entries.len(), 1);
    assert_eq!(batch.entries[0].source, IntelligenceSource::TerminalModes);
    assert!(matches!(
        batch.entries[0].event,
        SemanticEvent::InteractiveApplication(InteractiveApplicationState {
            alternate_screen: true,
            mouse_tracking: true,
            bracketed_paste: true,
            ..
        })
    ));
    session.feed(b"done").unwrap();
    assert_eq!(session.semantic_timeline(cursor).entries.len(), 1);
    session.feed(b"\x1b[?1049l\x1b[?1003l").unwrap();
    assert!(matches!(
        session.semantic_timeline(batch.next_revision).entries[0].event,
        SemanticEvent::InteractiveApplication(InteractiveApplicationState {
            alternate_screen: false,
            mouse_tracking: false,
            ..
        })
    ));
}

#[cfg(feature = "session")]
#[test]
fn application_evidence_does_not_require_history_or_accept_screen_text() {
    let mut session = replay();
    session.feed(b"vim awaiting input").unwrap();
    let before = session.activity_intelligence();
    assert!(!before.application.unwrap().alternate_screen);
    session.feed(b"\x1b[?1049h\x1b[?1003h").unwrap();
    let after = session.activity_intelligence();
    assert!(after.application.unwrap().alternate_screen);
    assert!(after.revision > before.revision);
    assert!(
        session
            .signal_transitions(before.revision)
            .transitions
            .iter()
            .any(|transition| {
                matches!(transition.kind, SignalTransitionKind::InteractiveApplication(application)
            if application.alternate_screen && application.mouse_tracking)
            })
    );
    assert!(!session.semantic_timeline(0).enabled);
}

#[test]
fn child_progress_cannot_clear_or_outlive_parent_progress() {
    let mut state = Intelligence::default();
    state.apply(Event::Progress {
        state: ProgressSignalState::Set,
        progress: Some(20),
    });
    state.apply(Event::Context(b"start=child;type=app"));
    state.apply(Event::ClearProgress);
    assert_eq!(state.snapshot().progress.unwrap().progress, Some(20));
    state.apply(Event::Progress {
        state: ProgressSignalState::Set,
        progress: Some(100),
    });
    assert_eq!(state.snapshot().progress.unwrap().progress, Some(100));
    state.apply(Event::Context(b"end=child"));
    assert_eq!(state.snapshot().progress.unwrap().progress, Some(20));
    state.apply(Event::Exited(0));
    assert!(state.snapshot().progress.is_none());
}
