use super::*;
use std::time::{Duration, Instant};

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
    assert!(!state.apply_at(shell(ShellPhase::OutputStart, None), end));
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
        assert!(!state.apply_at(shell(ShellPhase::PromptStart, None), at));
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
    assert!(!state.apply_at(Event::Reset, at));
    state.apply_at(shell(ShellPhase::PromptStart, None), at);
    state.apply_at(shell(ShellPhase::OutputStart, None), at);
    assert!(state.latest_command().unwrap().id > latest);
    assert!(state.prompts().next().unwrap().id > last.id);
}
