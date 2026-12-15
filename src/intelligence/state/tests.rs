use super::*;

fn shell(phase: ShellPhase, exit_code: Option<i32>) -> Event<'static> {
    Event::Shell {
        phase,
        exit_code,
        prompt_kind: None,
        command_reported: false,
        error_reported: false,
    }
}

#[test]
fn prompt_and_pty_exit_do_not_replace_command_completion() {
    let mut state = Intelligence::default();
    assert!(state.apply(shell(ShellPhase::PromptStart, None)));
    assert!(state.snapshot().last_command.is_none());
    let end = shell(ShellPhase::CommandEnd, Some(7));
    assert!(state.apply(end));
    let first = state.revision();
    assert!(state.apply(end));
    let second = state.revision();
    assert!(second > first);
    assert!(state.apply(shell(ShellPhase::PromptStart, None)));
    assert!(!state.apply(shell(ShellPhase::PromptStart, None)));
    state.apply(Event::Exited(0));
    let snapshot = state.snapshot();
    assert_eq!(
        snapshot.last_command,
        Some(CommandCompletion {
            revision: second,
            exit_code: Some(7)
        })
    );
    assert_eq!(snapshot.process.unwrap().exit_code, 0);
    assert!(state.apply(Event::Reset));
    assert!(state.snapshot().last_command.is_none());
    assert_eq!(state.snapshot().process.unwrap().exit_code, 0);
}

#[test]
fn child_cannot_patch_parent_or_keep_its_status_after_close() {
    let mut state = Intelligence::default();
    state.apply(Event::Context(b"start=outer"));
    state.apply(Event::Agent(b"CodeAgent=parent;Status=running"));
    state.apply(Event::Context(b"start=inner"));
    assert!(!state.apply(Event::Agent(b"Status=finished")));
    state.apply(shell(ShellPhase::PromptStart, None));
    assert_eq!(
        state.snapshot().agent.unwrap().status,
        Some(AgentStatus::Running)
    );
    state.apply(Event::Agent(b"CodeAgent=child;Status=idle"));
    state.apply(Event::Context(b"end=outer"));
    assert!(state.snapshot().agent.is_none());
}

#[test]
fn invalid_keys_cannot_merge_or_clear_programs() {
    let mut state = Intelligence::default();
    let program = |id: &'static [u8], app: &'static [u8]| Event::Program {
        id,
        app,
        state: ProgramState::Working,
        kind: None,
        progress: None,
        title: b"",
        message: b"",
    };
    state.apply(program(b"task", b"cargo"));
    state.apply(program(b"task/test", b""));
    state.apply(program(b"tasks", b"other"));
    assert!(!state.apply(program(b"task/\xff", b"invalid")));
    assert!(!state.apply(Event::ClearProgram(b"task/")));
    assert_eq!(state.snapshot().programs[1].app, "cargo");
    state.apply(program(b"task", b"rustc"));
    assert_eq!(state.snapshot().programs[1].app, "rustc");
    state.apply(Event::ClearProgram(b"task"));
    assert_eq!(
        state
            .snapshot()
            .programs
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        ["tasks"]
    );
}
