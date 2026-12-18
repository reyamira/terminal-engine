use super::*;
#[cfg(feature = "session")]
use crate::{Session, SessionOptions};

mod commands;
#[cfg(feature = "session")]
mod lifecycle;
mod protocol;
#[cfg(feature = "session")]
mod reports;
mod retention;
#[cfg(feature = "session")]
mod signals;
mod timeline;

fn shell(phase: ShellPhase, exit_code: Option<i32>) -> Event<'static> {
    Event::Shell {
        protocol: ShellProtocol::Osc133,
        aid: b"",
        redraw: None,
        click_mode: None,
        special_key: None,
        click_events: None,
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
    assert!(state.apply(shell(ShellPhase::PromptStart, None)));
    state.apply(Event::Exited(0));
    let snapshot = state.snapshot();
    #[cfg(feature = "automation")]
    assert_eq!(state.primary_prompt(), Some(false));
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

#[cfg(feature = "session")]
fn replay() -> Session {
    Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        event_retention: Some(0),
        ..SessionOptions::default()
    })
    .unwrap()
}

#[cfg(feature = "session")]
fn report(session: &mut Session, fields: &str) {
    session
        .feed(format!("\x1b]7501;{fields}\x1b\\").as_bytes())
        .unwrap();
}

#[test]
fn display_text_removes_bidi_controls_and_is_utf8_bounded() {
    assert_eq!(
        display_text("a\u{202e}b\u{2066}c\u{200b}\n\0\u{feff}".as_bytes()),
        "abc"
    );
    assert_eq!(display_text(b"\xffx"), "\u{fffd}x");
    assert_eq!(display_text(b"a\xe2\x82\xff\nb"), "a\u{fffd}\u{fffd}b");
    let invalid = vec![0xff; DISPLAY_BYTES * 4];
    let bounded_invalid = display_text(&invalid);
    assert_eq!(bounded_invalid.len(), DISPLAY_BYTES / 3 * 3);
    assert!(
        bounded_invalid
            .chars()
            .all(|character| character == '\u{fffd}')
    );
    let bounded = display_text("€".repeat(DISPLAY_BYTES).as_bytes());
    assert!(bounded.len() <= DISPLAY_BYTES);
    assert!(bounded.chars().all(|character| character == '€'));
}
