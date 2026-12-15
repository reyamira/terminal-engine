use super::*;
use crate::{Session, SessionOptions, pty, vt};
use libghostty_vt::Terminal;
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, atomic::AtomicI32},
};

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

fn replay() -> Session {
    Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        event_retention: Some(0),
        ..SessionOptions::default()
    })
    .unwrap()
}

fn report(session: &mut Session, fields: &str) {
    session
        .feed(format!("\x1b]7501;{fields}\x1b\\").as_bytes())
        .unwrap();
}

#[test]
fn native_split_reports_deliver_all_fields_and_queries_use_the_pty() {
    let options = SessionOptions {
        event_retention: Some(0),
        ..SessionOptions::default()
    };
    let effects = Rc::new(RefCell::new(vt::Effects::new(&options).unwrap()));
    let (tx, mut rx) = pty::input::channel().unwrap();
    let mut terminal = Terminal::new(20, 3).unwrap();
    vt::callbacks(
        &mut terminal,
        &effects,
        Rc::new(crate::transport::Outbound::Owned(
            tx,
            Arc::new(AtomicI32::new(-1)),
        )),
    )
    .unwrap();
    // Split inside the introducer, the base64 field and the ST terminator.
    for chunk in [
        b"\x1b]75".as_slice(),
        b"01;state=blocked:kind=permission:progress=40:id=a/b:app=terraform:title=UG",
        b"xhbg==:msg=QXBwbHk/\x1b",
        b"\\",
    ] {
        terminal.vt_write(chunk);
    }
    let state = effects.borrow().intelligence.snapshot();
    assert_eq!(
        state.programs,
        [ProgramIntelligence {
            source: IntelligenceSource::ProgramStatus,
            id: "a/b".into(),
            state: ProgramState::Blocked,
            kind: Some(BlockedKind::Permission),
            progress: Some(40),
            app: "terraform".into(),
            app_inherited: false,
            title: "Plan".into(),
            message: "Apply?".into(),
        }]
    );
    terminal.vt_write(b"\x1b]7501;?\x1b");
    terminal.vt_write(b"\\\x1b]7501;?\x07");
    let replies: Vec<_> = std::iter::from_fn(|| rx.next_chunk().unwrap())
        .flatten()
        .collect();
    let reply =
        b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth";
    assert_eq!(
        replies,
        [reply.as_slice(), b"\x1b\\", reply.as_slice(), b"\x07"].concat()
    );
    // Queries and invalid native reports cannot change the current snapshot.
    terminal.vt_write(b"\x1b]7501;state=sleeping\x07\x1b]7501;state=idle:id=a//b\x07");
    assert_eq!(effects.borrow().intelligence.snapshot(), state);
}

#[test]
fn native_extensions_follow_stream_order_and_context_lifetime() {
    let mut session = replay();
    let bytes = concat!(
        "\x1b]3008;start=outer;type=remote;targethost=server\x1b\\",
        "\x1b]3008;start=agent;type=app\x07",
        "\x1b]26;CodeAgent=codex;Status=running;SessionId=YQ==\x1b\\",
        "\x1b]3008;start=test;type=command;comm=cargo\x07",
        "\x1b]26;Status=error\x07",
        "\x1b]133;D;7\x07\x1b]133;A\x07",
        "\x1b]3008;end=test;exit=failure;status=7\x1b\\",
    );
    for chunk in bytes.as_bytes().chunks(3) {
        session.feed(chunk).unwrap();
    }
    let state = session.intelligence();
    assert_eq!(state.contexts.len(), 2);
    assert_eq!(state.context_exit.unwrap().status, Some(7));
    let agent = state.agent.unwrap();
    assert_eq!(agent.context_id.as_deref(), Some("agent"));
    assert_eq!(agent.status, Some(AgentStatus::Running));
    session.feed(b"\x1b]26;Status=awaiting-input\x07").unwrap();
    assert_eq!(
        session.intelligence().agent.unwrap().status,
        Some(AgentStatus::AwaitingInput)
    );
    session
        .feed(b"\x1b]3008;start=outer;type=remote\x07\x1b]26;Status=idle\x07")
        .unwrap();
    let state = session.intelligence();
    assert!(state.agent.is_none() && state.context_exit.is_none());
    assert_eq!(state.contexts.len(), 1);
    assert!(state.contexts[0].target_host.is_none());
    session
        .feed(b"\x1b]26;CodeAgent=codex\x07\x1b]133;A\x07")
        .unwrap();
    assert!(session.intelligence().agent.is_none());
    session.feed(b"\x1b]26;CodeAgent=codex\x07\x1bc").unwrap();
    assert!(session.intelligence().agent.is_none());
    assert_eq!(session.intelligence().contexts, state.contexts);
}

#[test]
fn incomplete_cancelled_and_oversized_extensions_never_apply_a_prefix() {
    let mut session = replay();
    session
        .feed(b"\x1b]3008;start=root\x07\x1b]26;CodeAgent=codex;Status=idle\x07")
        .unwrap();
    let before = session.intelligence();
    session
        .feed(b"\x1b]3008;end=root\x18\x1b]26;Status=error\x1a")
        .unwrap();
    for prefix in ["3008;end=root", "26;Status=finished"] {
        let oversized = format!("\x1b]{prefix};unknown={}\x07", "x".repeat(16 * 1024));
        session.feed(oversized.as_bytes()).unwrap();
    }
    session.feed(b"\x1b]26;Status=running").unwrap();
    assert_eq!(session.intelligence(), before);
    session.feed(b"\x07").unwrap();
    assert_eq!(
        session.intelligence().agent.unwrap().status,
        Some(AgentStatus::Running)
    );
}

#[test]
fn replacement_inheritance_and_subtree_clear_are_dynamic() {
    let mut session = replay();
    report(&mut session, "state=working:app=cargo:msg=QnVpbGRpbmc=");
    report(
        &mut session,
        "state=blocked:kind=question:progress=0:id=build/test",
    );
    report(&mut session, "state=working:id=build:app=rustc");
    report(&mut session, "state=done:id=buildx");
    let state = session.intelligence();
    let child = state
        .programs
        .iter()
        .find(|record| record.id == "build/test")
        .unwrap();
    assert_eq!(
        (&*child.app, child.app_inherited, child.progress),
        ("rustc", true, Some(0))
    );
    // Replacing an ancestor with no app must expose the current root app.
    report(&mut session, "state=done:id=build");
    let state = session.intelligence();
    assert_eq!(
        state
            .programs
            .iter()
            .find(|record| record.id == "build/test")
            .unwrap()
            .app,
        "cargo"
    );
    report(&mut session, "state=done");
    let state = session.intelligence();
    assert!(state.programs[0].message.is_empty());
    assert!(
        state
            .programs
            .iter()
            .all(|record| record.app.is_empty() && !record.app_inherited)
    );
    // Clearing build must not clear buildx or the root.
    report(&mut session, "state=clear:id=build");
    assert_eq!(
        session
            .intelligence()
            .programs
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        ["", "buildx"]
    );
    report(&mut session, "state=clear");
    assert!(session.intelligence().programs.is_empty());
}

#[test]
fn eviction_uses_last_update_even_when_a_report_is_identical() {
    let mut session = replay();
    for index in 0..PROGRAM_LIMIT {
        report(&mut session, &format!("state=working:id=p{index}"));
    }
    let revision = session.intelligence().revision;
    report(&mut session, "state=working:id=p0");
    assert_eq!(session.intelligence().revision, revision);
    report(&mut session, "state=error:id=new");
    let state = session.intelligence();
    assert_eq!(state.programs.len(), PROGRAM_LIMIT);
    assert!(state.programs.iter().any(|record| record.id == "p0"));
    assert!(!state.programs.iter().any(|record| record.id == "p1"));
    assert!(state.programs.iter().any(|record| record.id == "new"));
}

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
    let mut session = replay();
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

#[test]
fn display_text_removes_bidi_controls_and_is_utf8_bounded() {
    assert_eq!(
        display_text("a\u{202e}b\u{2066}c\u{200b}\n\0\u{feff}".as_bytes()),
        "abc"
    );
    assert_eq!(display_text(b"\xffx"), "\u{fffd}x");
    let bounded = display_text("€".repeat(DISPLAY_BYTES).as_bytes());
    assert!(bounded.len() <= DISPLAY_BYTES);
    assert!(bounded.chars().all(|character| character == '€'));
    let mut session = replay();
    report(&mut session, "state=done:msg=QeKArmI="); // A + RLO + b, decoded by Ghostty.
    assert_eq!(session.intelligence().programs[0].message, "Ab");
}
