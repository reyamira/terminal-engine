use super::*;

#[test]
fn larger_budgets_retain_evidence_beyond_former_ceilings() {
    let policy = IntelligenceRetention {
        command_capacity: 300,
        prompt_capacity: 300,
        signal_capacity: 5000,
        timeline_capacity: 5000,
    };
    let mut state = Intelligence::with_retention_policy(policy);
    for _ in 0..300 {
        state.apply(shell(ShellPhase::PromptStart, None));
        state.apply(shell(ShellPhase::OutputStart, None));
        state.apply(shell(ShellPhase::CommandEnd, Some(0)));
    }
    for _ in 0..3300 {
        state.apply(Event::Bell);
    }
    assert_eq!(state.retention_policy(), policy);
    assert_eq!(state.commands().len(), 300);
    assert_eq!(state.prompts().len(), 300);
    assert!(state.command(CommandId(1)).is_some());
    assert_eq!(state.signal_transitions(0).transitions.len(), 4200);
    let timeline = state.semantic_timeline(0);
    assert_eq!(timeline.entries.len(), 4200);
    assert!(!timeline.gap);
}

#[test]
fn shrinking_keeps_newest_prompts_and_live_parent_commands() {
    let mut state = Intelligence::default();
    state.apply(Event::Context(b"start=outer;type=shell"));
    state.apply(shell(ShellPhase::OutputStart, None));
    let parent = state.active_command().unwrap().id;
    state.apply(Event::Context(b"start=inner;type=shell"));
    for _ in 0..3 {
        state.apply(shell(ShellPhase::PromptStart, None));
        state.apply(shell(ShellPhase::OutputStart, None));
        state.apply(shell(ShellPhase::CommandEnd, Some(0)));
    }
    let newest_prompt = state.prompts().next_back().unwrap().id;
    state.apply(shell(ShellPhase::OutputStart, None));
    let child = state.active_command().unwrap().id;
    let policy = IntelligenceRetention {
        command_capacity: 0,
        prompt_capacity: 1,
        signal_capacity: 1,
        timeline_capacity: 0,
    };
    state.set_retention_policy(policy);
    assert_eq!(state.commands().len(), 2);
    assert_eq!(state.prompts().next().unwrap().id, newest_prompt);
    assert_eq!(state.prompts().len(), 1);
    assert!(state.command(parent).unwrap().is_active());
    assert_eq!(state.command(child).unwrap().parent_id, Some(parent));
    let signal_cursor = state.revision();
    state.apply(Event::Context(b"end=inner"));
    assert!(state.command(child).is_none());
    assert_eq!(state.active_command().unwrap().id, parent);
    state.apply(shell(ShellPhase::CommandEnd, Some(7)));
    assert_eq!(state.commands().len(), 0);
    assert_eq!(state.latest_command().unwrap().exit_code, Some(7));
    assert!(state.signal_transitions(signal_cursor).gap);
    state.apply(Event::Reset);
    assert_eq!(state.retention_policy(), policy);
}

#[test]
fn disabled_signal_history_does_not_disable_timeline_or_current_reports() {
    let mut state = Intelligence::with_retention_policy(IntelligenceRetention {
        command_capacity: 0,
        prompt_capacity: 0,
        signal_capacity: 0,
        timeline_capacity: 8,
    });
    state.apply(shell(ShellPhase::PromptStart, None));
    state.apply(shell(ShellPhase::OutputStart, None));
    let command = state.active_command().unwrap().id;
    state.apply(shell(ShellPhase::CommandEnd, Some(9)));
    assert!(state.commands().next().is_none());
    assert!(state.prompts().next().is_none());
    let signals = state.signal_transitions(0);
    assert!(signals.transitions.is_empty() && signals.gap);
    assert!(!state.signal_transition_matches(0, |_| true).matched);
    assert_eq!(state.snapshot().last_command.unwrap().exit_code, Some(9));
    let timeline = state.semantic_timeline(0);
    let completion = timeline.entries.last().unwrap().command.as_ref().unwrap();
    assert_eq!(completion.id, command.0);
    assert!(completion.completion_observed);
    assert_eq!(completion.exit_code, Some(9));
    state.set_retention_policy(IntelligenceRetention {
        command_capacity: 0,
        prompt_capacity: 0,
        signal_capacity: 0,
        timeline_capacity: 0,
    });
    let cursor = state.semantic_timeline(0).next_revision;
    state.apply(Event::Bell);
    let omitted = state.semantic_timeline(cursor);
    assert!(omitted.gap && omitted.entries.is_empty());
    state.set_retention_policy(IntelligenceRetention::default());
    state.apply(shell(ShellPhase::OutputStart, None));
    assert!(state.active_command().unwrap().id > command);
}

#[cfg(feature = "session")]
#[test]
fn session_retention_keeps_output_anchors_above_the_old_capacity() {
    let policy = IntelligenceRetention {
        command_capacity: 300,
        prompt_capacity: 300,
        signal_capacity: 0,
        timeline_capacity: 0,
    };
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        event_retention: Some(0),
        intelligence_retention: policy,
        ..SessionOptions::default()
    })
    .unwrap();
    for _ in 0..260 {
        session
            .feed(b"\x1b]133;A\x07\x1b]133;C\x07line\r\n\x1b]133;D;0\x07")
            .unwrap();
    }
    assert_eq!(session.intelligence_retention(), policy);
    assert_eq!(session.command_history().commands().len(), 260);
    assert_eq!(
        session
            .command_output(CommandId(1))
            .unwrap()
            .unwrap()
            .trim(),
        "line"
    );
    assert!(session.scroll_to_prompt(PromptId(1)).unwrap());
    session.set_intelligence_retention(IntelligenceRetention {
        command_capacity: 0,
        prompt_capacity: 0,
        ..policy
    });
    assert!(session.command_history().commands().next().is_none());
    assert!(!session.scroll_to_command(CommandId(1)).unwrap());
    assert!(!session.scroll_to_prompt(PromptId(1)).unwrap());
}

#[cfg(feature = "document")]
#[test]
fn disabling_history_does_not_drop_document_boundaries_or_output() {
    use crate::document::{Boundary, Options, Output, Unavailable};
    let mut session = Session::replay(SessionOptions {
        event_retention: Some(0),
        intelligence_retention: IntelligenceRetention {
            command_capacity: 0,
            prompt_capacity: 0,
            signal_capacity: 0,
            timeline_capacity: 0,
        },
        ..SessionOptions::default()
    })
    .unwrap();
    session.start_document(Options::default()).unwrap();
    session
        .feed(
            concat!(
                "\x1b]133;C\x07root\r\n",
                "\x1b]3008;start=outer;type=shell\x07",
                "\x1b]133;C\x07outer\r\n",
                "\x1b]3008;start=inner;type=shell\x07",
                "\x1b]133;C\x07inner\r\n",
                "\x1b]3008;end=outer\x07",
            )
            .as_bytes(),
        )
        .unwrap();
    {
        let document = session.document().unwrap();
        let entries: Vec<_> = document.commands().collect();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| {
            entry.boundary == Boundary::ContextExit
                && entry.output == Output::Unavailable(Unavailable::MissingCompletion)
                && entry.exit_code.is_none()
        }));
    }
    session.feed(b"\x1b]133;D;0\x07").unwrap();
    assert!(session.command_history().commands().next().is_none());
    let document = session.stop_document().unwrap();
    let root = document
        .commands()
        .find(|entry| entry.command_id == 1)
        .unwrap();
    assert_eq!(root.boundary, Boundary::Completed);
    assert!(root.output.text().unwrap().contains("root"));
}

#[cfg(feature = "document")]
#[test]
fn prompt_after_nested_context_exit_does_not_duplicate_document_commands() {
    use crate::document::{Boundary, Options, Output, Unavailable};
    for command_capacity in [0, COMMAND_HISTORY_LIMIT] {
        let mut session = Session::replay(SessionOptions {
            event_retention: Some(0),
            intelligence_retention: IntelligenceRetention {
                command_capacity,
                prompt_capacity: 0,
                signal_capacity: 0,
                timeline_capacity: 0,
            },
            ..SessionOptions::default()
        })
        .unwrap();
        session.start_document(Options::default()).unwrap();
        session
            .feed(
                concat!(
                    "\x1b]3008;start=outer;type=shell\x07",
                    "\x1b]133;C\x07outer\r\n",
                    "\x1b]3008;start=inner;type=shell\x07",
                    "\x1b]133;C\x07inner\r\n",
                    "\x1b]3008;end=outer\x07",
                )
                .as_bytes(),
            )
            .unwrap();
        assert!(session.active_command().is_none());
        assert_eq!(session.document().unwrap().commands().len(), 2);
        session.feed(b"\x1b]133;A\x07\x1b]133;A\x07").unwrap();
        assert_eq!(
            session.command_history().commands().len(),
            if command_capacity == 0 { 0 } else { 2 }
        );
        let document = session.stop_document().unwrap();
        let entries: Vec<_> = document.commands().collect();
        assert_eq!(entries.len(), 2);
        assert_ne!(entries[0].command_id, entries[1].command_id);
        assert!(entries.iter().all(|entry| {
            entry.boundary == Boundary::ContextExit
                && entry.output == Output::Unavailable(Unavailable::MissingCompletion)
                && entry.exit_code.is_none()
        }));
    }
}
