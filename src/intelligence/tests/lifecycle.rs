use super::*;
use crate::vt;
use libghostty_vt::Terminal;
use std::{cell::RefCell, rc::Rc};

#[test]
fn prompt_exit_focus_and_reset_have_separate_lifecycles() {
    let mut session = replay();
    for (id, state) in [
        ("idle", "idle"),
        ("work", "working"),
        ("wait", "blocked"),
        ("done", "done"),
        ("error", "error"),
    ] {
        report(&mut session, &format!("state={state}:id={id}"));
    }
    session.feed(b"\x1b]133;A\x07").unwrap();
    assert_eq!(
        session
            .intelligence()
            .programs
            .iter()
            .map(|record| record.state)
            .collect::<Vec<_>>(),
        [ProgramState::Done, ProgramState::Error]
    );
    let revision = session.intelligence().revision;
    session.feed(b"\x1b]133;A\x07").unwrap();
    assert_eq!(session.intelligence().revision, revision);
    session.focus(false).unwrap();
    assert_eq!(session.intelligence().programs.len(), 2);
    session.focus(true).unwrap();
    assert!(session.intelligence().programs.is_empty());
    report(&mut session, "state=working:id=work");
    report(&mut session, "state=done:id=done");
    session.feed(b"\x1b]133;D;7\x07").unwrap();
    assert_eq!(session.intelligence().shell.unwrap().exit_code, Some(7));
    assert_eq!(session.intelligence().programs.len(), 1);
    let completion = session.intelligence().last_command.unwrap();
    assert_eq!(
        completion,
        CommandCompletion {
            revision: session.intelligence().revision,
            exit_code: Some(7),
        }
    );
    session.feed(b"\x1b]133;A\x07").unwrap();
    assert_eq!(
        session.intelligence().shell.unwrap().phase,
        ShellPhase::PromptStart
    );
    assert_eq!(session.intelligence().last_command, Some(completion));

    let options = SessionOptions {
        event_retention: Some(0),
        ..SessionOptions::default()
    };
    let effects = Rc::new(RefCell::new(vt::Effects::new(&options).unwrap()));
    let mut terminal = Terminal::new(20, 3).unwrap();
    vt::callbacks(
        &mut terminal,
        &effects,
        Rc::new(crate::transport::Outbound::Replay),
        &options,
    )
    .unwrap();
    terminal.vt_write(b"\x1b]7501;state=working:id=w\x07\x1b]7501;state=error:id=e\x07");
    terminal.vt_write(b"\x1b]3008;start=shell\x07\x1b]26;CodeAgent=codex\x07");
    terminal.vt_write(b"\x1b]3008;start=child;type=shell\x07");
    effects.borrow_mut().apply_intelligence(Event::Exited(12));
    let state = effects.borrow().intelligence.snapshot();
    assert!(state.contexts.is_empty() && state.agent.is_none());
    assert_eq!(
        state
            .programs
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        ["e"]
    );
    assert_eq!(state.process.unwrap().exit_code, 12);
    terminal
        .vt_write(b"\x1b]2;label\x07\x1b]7;file:///tmp\x07\x1b]9;4;1;42\x07\x07\x1b]9;notice\x07");
    terminal.vt_write(b"\x1b[!p");
    assert!(effects.borrow().intelligence.snapshot().title.is_some());
    terminal.vt_write(b"\x1bc");
    let state = effects.borrow().intelligence.snapshot();
    assert!(state.programs.is_empty());
    assert!(state.title.is_none() && state.cwd.is_none() && state.progress.is_none());
    assert!(state.shell.is_none() && state.bell.is_none() && state.notification.is_none());
    assert_eq!(state.process.unwrap().exit_code, 12); // RIS cannot undo an observed process exit.
    assert_eq!(effects.borrow_mut().cwd_changed.take(), Some(None));
}

#[test]
fn other_native_signals_never_invent_program_state_or_expose_command_text() {
    let mut session = Session::replay(SessionOptions {
        event_retention: Some(32),
        ..Default::default()
    })
    .unwrap();
    session.feed(b"\x1b]2;Agent needs approval\x07\x1b]7;file:///tmp\x07\x1b]9;4;2;42\x07\x07\x1b]777;notify;Agent;done\x07").unwrap();
    session
        .feed(b"\x1b]133;C;cmdline_url=secret%20token\x07")
        .unwrap();
    let state = session.intelligence();
    assert!(state.programs.is_empty());
    assert!(state.foreground.is_none() && state.process.is_none() && state.replay);
    assert_eq!(state.title.as_ref().unwrap().text, "Agent needs approval");
    assert_eq!(state.cwd.as_ref().unwrap().source, IntelligenceSource::Cwd);
    assert_eq!(
        state.progress.as_ref().unwrap().state,
        ProgressSignalState::Error
    );
    assert_eq!(state.bell.as_ref().unwrap().count, 1);
    assert_eq!(
        state.notification.as_ref().unwrap().source,
        IntelligenceSource::DesktopNotification
    );
    assert!(state.shell.as_ref().unwrap().command_reported);
    assert!(!serde_json::to_string(&state).unwrap().contains("secret"));
    session.feed(b"\x1b]133;D;0;err=private\x07").unwrap();
    let state = session.intelligence();
    assert!(state.shell.as_ref().unwrap().error_reported);
    assert_eq!(state.shell.as_ref().unwrap().exit_code, Some(0));
    assert!(!serde_json::to_string(&state).unwrap().contains("private"));
    let journal = serde_json::to_string(&session.events(0).unwrap()).unwrap();
    assert!(!journal.contains("secret") && !journal.contains("private"));
    assert!(journal.contains("command_reported") && journal.contains("error_reported"));
    assert!(state.programs.is_empty());
    session.focus(true).unwrap();
    let state = session.intelligence();
    assert!(state.bell.is_none() && state.notification.is_none());
    assert!(state.progress.is_some()); // Focus is not a progress or shell reset.
    session.feed(b"\x1b]9;4;0\x07").unwrap();
    assert!(session.intelligence().progress.is_none());
}

#[test]
fn current_state_survives_journal_eviction_but_not_snapshot_restore() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        event_retention: Some(2),
        ..SessionOptions::default()
    })
    .unwrap();
    report(&mut session, "state=working:app=cargo:msg=QnVpbGRpbmc=");
    let changed = session.events(0).unwrap();
    let event = changed
        .events
        .iter()
        .find(|event| event.kind == "intelligence_changed")
        .unwrap();
    assert_eq!(event.data["source"], "program_status");
    assert!(
        !serde_json::to_string(&changed)
            .unwrap()
            .contains("Building")
    );
    session
        .feed(b"\x1b]3008;start=remote;hostname=private-host\x07\x1b]26;CodeAgent=codex\x07")
        .unwrap();
    let changes = session.events(changed.next_sequence).unwrap();
    let event = changes
        .events
        .iter()
        .find(|event| event.kind == "intelligence_changed")
        .unwrap();
    assert_eq!(event.data["source"], "agent_metadata");
    assert_eq!(event.data["revision"], session.intelligence().revision);
    assert!(!serde_json::to_string(&changes).unwrap().contains("codex"));
    for _ in 0..3 {
        session.feed(b"plain output").unwrap();
    }
    assert!(session.events(0).unwrap().gap);
    assert_eq!(session.intelligence().programs[0].message, "Building");
    let restored =
        Session::restore(&session.snapshot().unwrap(), SessionOptions::default()).unwrap();
    let restored = restored.intelligence();
    assert!(
        restored.programs.is_empty() && restored.shell.is_none() && restored.foreground.is_none()
    );
    assert!(restored.contexts.is_empty() && restored.agent.is_none());
    assert_eq!(restored.revision, 0);
    assert!(restored.replay);
}
