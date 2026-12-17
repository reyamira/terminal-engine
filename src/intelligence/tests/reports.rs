use super::*;
#[cfg(feature = "pty")]
use crate::{pty, vt};
#[cfg(feature = "pty")]
use libghostty_vt::Terminal;
#[cfg(feature = "pty")]
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, atomic::AtomicI32},
};

#[cfg(feature = "pty")]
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
        &options,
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
            context_id: None,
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
    assert!(session.intelligence().revision > revision);
    report(&mut session, "state=error:id=new");
    let state = session.intelligence();
    assert_eq!(state.programs.len(), PROGRAM_LIMIT);
    assert!(state.programs.iter().any(|record| record.id == "p0"));
    assert!(!state.programs.iter().any(|record| record.id == "p1"));
    assert!(state.programs.iter().any(|record| record.id == "new"));
}

#[test]
fn native_program_text_is_display_sanitized() {
    let mut session = replay();
    report(&mut session, "state=done:msg=QeKArmI=");
    assert_eq!(session.intelligence().programs[0].message, "Ab");
}
