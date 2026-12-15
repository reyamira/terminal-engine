use super::super::*;
use crate::{ScrollNavigation, SelectionInput, Theme};
use libghostty_vt::mode::Mode;
#[cfg(feature = "pty")]
use std::sync::Arc;
#[cfg(feature = "pty")]
use std::time::Duration;

#[cfg(feature = "pty")]
fn ended_session() -> Session {
    let mut session = Session::spawn(SessionOptions {
        shell: Some("/usr/bin/true".into()),
        shell_integration: false,
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    session.set_waker(Arc::new(move || {
        let _ = sender.send(());
    }));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        session.tick().unwrap();
        if !session.is_alive() && session.output_drained() {
            return session;
        }
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
}

fn prepare_retained_output(session: &mut Session) {
    session
        .terminal
        .vt_write(b"first\r\nsecond\r\nthird\r\nfourth\r\nretained");
    for mode in [
        Mode::FOCUS_EVENT,
        Mode::ANY_MOUSE,
        Mode::COLOR_SCHEME_REPORT,
    ] {
        session.terminal.set_mode(mode, true).unwrap();
    }
    // Resizing must not send this native automatic report to an ended PTY.
    session.terminal.vt_write(b"\x1b[?2048h");
    session.changed();
    session.finish_tick().unwrap();
}

fn assert_retained_inspection(session: &mut Session, expected_input_error: &str) {
    let original = session.info();
    assert!(!original.alive);
    assert!(session.terminal.mode(Mode::FOCUS_EVENT).unwrap());
    assert!(session.terminal.mode(Mode::ANY_MOUSE).unwrap());
    assert!(!session.mouse_tracking().unwrap());
    session.set_preedit("pending").unwrap();
    session.focus(true).unwrap();
    session.focus(false).unwrap();
    assert!(session.frame().unwrap().preedit.is_empty());
    session.resize(24, 4, 11, 21).unwrap();
    let resized = session.info();
    assert_eq!(
        (
            resized.columns,
            resized.rows,
            resized.cell_width,
            resized.cell_height
        ),
        (24, 4, 11, 21)
    );
    let mut theme = Theme::default();
    theme.background = Some(0xffffff);
    session.set_theme(&theme).unwrap();
    assert_eq!(session.theme().unwrap().defaults.background, Some(0xffffff));
    assert!(
        session
            .read("screen", "plain")
            .unwrap()
            .contains("retained")
    );
    let selected = session
        .select(SelectionInput {
            kind: "all".into(),
            column: 0,
            row: 0,
            end_column: None,
            end_row: None,
            rectangle: false,
        })
        .unwrap();
    assert!(selected.contains("retained"));
    assert_eq!(session.selection_text().unwrap(), selected);
    session.clear_selection().unwrap();
    assert_eq!(session.search("retained", None).unwrap().total_matches, 1);
    session.scroll(ScrollNavigation::Top).unwrap();
    assert!(session.info().viewport_offset > 0);
    session.scroll(ScrollNavigation::Bottom).unwrap();
    assert_eq!(session.info().viewport_offset, 0);
    let frame = session.frame().unwrap();
    assert_eq!((frame.columns, frame.rows), (24, 4));
    assert_eq!(
        session.key("enter").unwrap_err().to_string(),
        expected_input_error
    );
    session.set_preedit("pending commit").unwrap();
    assert_eq!(
        session.commit_text("\u{f700}").unwrap_err().to_string(),
        expected_input_error
    );
    assert_eq!(session.frame().unwrap().preedit, "pending commit");
    assert_eq!(
        session.paste(b"must not run").unwrap_err().to_string(),
        expected_input_error
    );
    assert_eq!(
        session.send(b"must not run").unwrap_err().to_string(),
        expected_input_error
    );
    assert!(session.terminal.mode(Mode::FOCUS_EVENT).unwrap());
    assert!(session.terminal.mode(Mode::ANY_MOUSE).unwrap());
    let retained = session.info();
    assert_eq!(
        (retained.kind, retained.pid, retained.exit_code),
        (original.kind, original.pid, original.exit_code)
    );
    assert!(!retained.alive);
}

#[cfg(feature = "pty")]
#[test]
fn ended_session_retains_inspection_and_native_layout_without_process_input() {
    let mut session = ended_session();
    assert!(session.info().pid.is_some());
    assert_eq!(session.info().exit_code, Some(0));
    prepare_retained_output(&mut session);
    assert_retained_inspection(&mut session, "shell has exited");
}

#[test]
fn restored_replay_retains_reporting_modes_without_process_input() {
    let mut source = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    prepare_retained_output(&mut source);
    let mut restored =
        Session::restore(&source.snapshot().unwrap(), SessionOptions::default()).unwrap();
    assert_eq!(restored.info().pid, None);
    assert_retained_inspection(&mut restored, "replay session has no PTY input transport");
    restored.terminal.vt_write(b"\x1b[?1049h\x1b[?1007h");
    restored.changed();
    restored.finish_tick().unwrap();
    assert!(restored.info().alternate_screen);
    assert!(!restored.alternate_scroll().unwrap());
}
