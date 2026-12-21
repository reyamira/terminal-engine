use super::*;
use std::time::Duration;
use web_time::Instant;

#[test]
fn command_timing_uses_explicit_markers_and_preserves_repeated_ends() {
    let mut state = Intelligence::default();
    let start = Instant::now();
    let end = start + Duration::from_nanos(1_234_567);
    state.apply_at(shell(ShellPhase::PromptStart, None), start);
    let prompt = *state.prompts().next().unwrap();
    state.apply_at(shell(ShellPhase::InputStart, None), start);
    assert!(state.active_command().is_none());
    state.apply_at(shell(ShellPhase::OutputStart, None), start);
    let id = state.active_command().unwrap().id;
    assert!(state.apply_at(shell(ShellPhase::OutputStart, None), end));
    assert_eq!(state.active_command().unwrap().started_at, Some(start));
    state.apply_at(shell(ShellPhase::CommandEnd, Some(7)), end);
    let command = *state.command(id).unwrap();
    assert_eq!(command.prompt_id, Some(prompt.id));
    assert_eq!(command.started_at, Some(start));
    assert_eq!(command.ended_at, Some(end));
    assert_eq!(command.duration(), Some(Duration::from_nanos(1_234_567)));
    assert_eq!(command.revision, state.revision());
    assert_eq!(state.last_failure(), Some(&command));
    assert!(state.active_command().is_none());
    state.apply_at(shell(ShellPhase::CommandEnd, Some(7)), end);
    let repeated = *state.latest_command().unwrap();
    assert!(repeated.id > id);
    assert!(repeated.revision > command.revision);
    assert_eq!(repeated.started_at, None);
    assert_eq!(repeated.duration(), None);
    assert_eq!(repeated.prompt_id, None);
    state.apply_at(shell(ShellPhase::PromptStart, None), end);
    state.apply_at(Event::Exited(0), end);
    assert_eq!(state.last_completed_command(), Some(&repeated));
}

#[test]
fn command_boundaries_never_infer_completion_or_exit_status() {
    let mut state = Intelligence::default();
    let start = Instant::now();
    let boundary = start + Duration::from_millis(2);
    state.apply_at(shell(ShellPhase::OutputStart, None), start);
    let id = state.active_command().unwrap().id;
    let mut auxiliary = shell(ShellPhase::PromptStart, None);
    if let Event::Shell { prompt_kind, .. } = &mut auxiliary {
        *prompt_kind = Some(ShellPromptKind::Right);
    }
    state.apply_at(auxiliary, boundary);
    assert_eq!(state.active_command().unwrap().id, id);
    assert_eq!(state.prompts().count(), 0);
    state.apply_at(shell(ShellPhase::PromptStart, None), boundary);
    let command = state.command(id).unwrap();
    assert_eq!(command.boundary, Some(CommandBoundary::PromptStart));
    assert_eq!(command.boundary_at, Some(boundary));
    assert!(command.ended_at.is_none() && command.duration().is_none());
    assert!(state.active_command().is_none() && state.last_failure().is_none());
    state.apply_at(shell(ShellPhase::OutputStart, None), start);
    let id = state.active_command().unwrap().id;
    state.apply_at(Event::Exited(9), boundary);
    let command = state.command(id).unwrap();
    assert_eq!(command.boundary, Some(CommandBoundary::ProcessExit));
    assert_eq!(command.boundary_at, Some(boundary));
    assert!(command.exit_code.is_none() && command.duration().is_none());
    assert!(state.last_completed_command().is_none());
    assert!(state.last_failure().is_none());
    state.apply_at(shell(ShellPhase::OutputStart, None), boundary);
    state.apply_at(shell(ShellPhase::CommandEnd, Some(0)), start);
    assert!(state.latest_command().unwrap().duration().is_none());
}

#[test]
fn command_history_is_bounded_navigable_and_reset_does_not_reuse_ids() {
    let mut state = Intelligence::default();
    let at = Instant::now();
    for index in 0..=COMMAND_HISTORY_LIMIT.max(PROMPT_HISTORY_LIMIT) {
        state.apply_at(shell(ShellPhase::PromptStart, None), at);
        assert!(state.apply_at(shell(ShellPhase::PromptStart, None), at));
        state.apply_at(shell(ShellPhase::OutputStart, None), at);
        state.apply_at(
            shell(ShellPhase::CommandEnd, Some(if index == 0 { 8 } else { 0 })),
            at,
        );
    }
    assert_eq!(state.commands().len(), COMMAND_HISTORY_LIMIT);
    assert_eq!(state.prompts().len(), PROMPT_HISTORY_LIMIT);
    assert!(state.command(CommandId(1)).is_none());
    assert!(state.prompt(PromptId(1)).is_none());
    assert!(state.last_failure().is_none());
    let first = *state.prompts().next().unwrap();
    let last = *state.prompts().next_back().unwrap();
    assert_eq!(state.next_prompt(PromptId(1)), Some(&first));
    assert!(state.previous_prompt(first.id).is_none());
    assert_eq!(
        state.next_prompt(first.id).unwrap().id,
        PromptId(first.id.0 + 1)
    );
    assert_eq!(
        state.previous_prompt(last.id).unwrap().id,
        PromptId(last.id.0 - 1)
    );
    assert!(state.next_prompt(last.id).is_none());
    let latest = state.latest_command().unwrap().id;
    state.apply_at(Event::Acknowledge, at);
    assert_eq!(state.latest_command().unwrap().id, latest);
    assert!(state.apply_at(Event::Reset, at));
    assert_eq!(state.commands().len(), 0);
    assert_eq!(state.prompts().len(), 0);
    assert!(state.latest_command().is_none() && state.active_command().is_none());
    assert!(state.apply_at(Event::Reset, at));
    state.apply_at(shell(ShellPhase::PromptStart, None), at);
    state.apply_at(shell(ShellPhase::OutputStart, None), at);
    assert!(state.latest_command().unwrap().id > latest);
    assert!(state.prompts().next().unwrap().id > last.id);
}

#[cfg(feature = "session")]
#[test]
fn nested_shells_preserve_parent_command_identity_status_and_output() {
    let mut session = replay();
    session.set_semantic_timeline_capacity(64);
    session
        .feed(
            concat!(
                "\x1b]3008;start=outer;type=shell\x07\x1b]133;A\x07",
                "\x1b]3008;start=outer-command;type=command\x07\x1b]133;C\x07outer-before\r\n",
            )
            .as_bytes(),
        )
        .unwrap();
    let parent = session.active_command().unwrap().id;
    session
        .feed(
            concat!(
                "\x1b]3008;start=inner;type=shell\x07\x1b]133;A\x07",
                "\x1b]3008;start=inner-command;type=command\x07\x1b]133;C\x07child\r\n",
                "\x1b]133;D;7\x07\x1b]3008;end=inner-command;status=7\x07",
                "\x1b]133;A\x07\x1b]3008;end=inner\x07",
            )
            .as_bytes(),
        )
        .unwrap();
    let child = session.last_completed_command().unwrap();
    assert_eq!(child.parent_id, Some(parent));
    assert_eq!(child.exit_code, Some(7));
    assert_eq!(session.active_command().unwrap().id, parent);
    assert!(!session.at_prompt().unwrap());
    assert_eq!(session.command(parent).unwrap().boundary, None);
    session
        .feed(
            concat!(
                "outer-after\r\n\x1b]133;D;0\x07",
                "\x1b]3008;end=outer-command;status=0\x07\x1b]133;A\x07",
            )
            .as_bytes(),
        )
        .unwrap();
    assert_eq!(session.last_completed_command().unwrap().id, parent);
    assert_eq!(session.command(parent).unwrap().exit_code, Some(0));
    assert_eq!(session.command(child.id).unwrap().exit_code, Some(7));
    let output = session.command_output(parent).unwrap().unwrap();
    assert!(output.contains("outer-before") && output.contains("outer-after"));
    assert_eq!(
        session.command_output(child.id).unwrap().unwrap().trim(),
        "child"
    );
    assert!(session.semantic_timeline(0).entries.iter().any(|entry| {
        entry
            .command
            .as_ref()
            .is_some_and(|command| command.id == child.id.0 && command.parent_id == Some(parent.0))
    }));
}

#[test]
fn closing_shell_scope_never_completes_its_unfinished_command() {
    let mut state = Intelligence::default();
    state.apply(Event::Context(b"start=outer;type=shell"));
    state.apply(shell(ShellPhase::OutputStart, None));
    let parent = state.active_command().unwrap().id;
    state.apply(Event::Context(b"start=inner;type=shell"));
    state.apply(shell(ShellPhase::OutputStart, None));
    let child = state.active_command().unwrap().id;
    state.apply(Event::Context(b"end=inner"));
    assert_eq!(
        state.command(child).unwrap().boundary,
        Some(CommandBoundary::ContextExit)
    );
    assert_eq!(state.command(child).unwrap().exit_code, None);
    assert_eq!(state.active_command().unwrap().id, parent);
    assert!(state.last_completed_command().is_none());
}

#[test]
fn nested_history_eviction_keeps_active_parent_evidence() {
    let mut state = Intelligence::default();
    state.apply(Event::Context(b"start=outer;type=shell"));
    state.apply(shell(ShellPhase::OutputStart, None));
    let parent = state.active_command().unwrap().id;
    state.apply(Event::Context(b"start=inner;type=shell"));
    for _ in 0..=COMMAND_HISTORY_LIMIT {
        state.apply(shell(ShellPhase::OutputStart, None));
        assert_eq!(state.active_command().unwrap().parent_id, Some(parent));
        state.apply(shell(ShellPhase::CommandEnd, Some(0)));
    }
    state.apply(Event::Context(b"end=inner"));
    assert_eq!(state.active_command().unwrap().id, parent);
    state.apply(shell(ShellPhase::CommandEnd, Some(7)));
    assert_eq!(state.command(parent).unwrap().exit_code, Some(7));
    assert_eq!(state.commands().len(), COMMAND_HISTORY_LIMIT);
}
