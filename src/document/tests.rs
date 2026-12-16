use super::*;
use crate::{Event, Session, SessionOptions};

fn session(options: Options) -> Result<Session> {
    let mut session = Session::replay(SessionOptions {
        columns: 24,
        rows: 4,
        ..SessionOptions::default()
    })?;
    session.start_document(options)?;
    Ok(session)
}

#[test]
fn same_feed_completion_freezes_outputs_and_screens_before_rewrites() -> Result<()> {
    let mut session = session(Options {
        capture_screens: true,
        ..Options::default()
    })?;
    session.feed(b"\x1b]133;C\x07first\x1b]133;D;2\x07\r\x1b[2K\x1b]133;C\x07second\x1b]133;D;0\x07\r\x1b[2Koverwritten")?;
    let document = session.stop_document().unwrap();
    let commands: Vec<_> = document.commands().collect();
    assert_eq!(commands[0].output.text(), Some("first"));
    assert_eq!(commands[1].output.text(), Some("second"));
    assert_eq!(commands[0].exit_code, Some(2));
    assert_eq!(
        document
            .next_command(commands[0].reference)
            .unwrap()
            .reference,
        commands[1].reference
    );
    assert_eq!(
        document
            .previous_command(commands[1].reference)
            .unwrap()
            .reference,
        commands[0].reference
    );
    let first = commands[0]
        .restore_screen(SessionOptions::default())?
        .expect("native screen snapshot");
    assert!(first.read("screen", "plain")?.contains("first"));
    assert!(!first.read("screen", "plain")?.contains("second"));
    assert_eq!(document.search("second")[0].range, 0..6);
    assert_eq!(
        document.resolve(document.search("first")[0].reference),
        Some("first")
    );
    assert!(document.search("").is_empty());
    assert!(document.search("First").is_empty());
    Ok(())
}

#[test]
fn bounded_retention_drops_old_refs_and_distinguishes_oversize_from_empty() -> Result<()> {
    let mut session = session(Options {
        max_commands: 2,
        max_bytes: 5,
        max_output_bytes: 5,
        ..Options::default()
    })?;
    session.feed(b"\x1b]133;C\x07abc\x1b]133;D\x07")?;
    let old = session
        .document()
        .unwrap()
        .commands()
        .next()
        .unwrap()
        .reference;
    session.feed(b"\r\n\x1b]133;C\x07def\x1b]133;D\x07\r\n\x1b]133;C\x07toolong\x1b]133;D\x07\x1b]133;C\x07\x1b]133;D\x07")?;
    let mut document = session.stop_document().unwrap();
    assert!(document.command(old).is_none());
    assert!(document.retained_bytes() <= 5);
    let entries: Vec<_> = document.commands().collect();
    assert_eq!(
        entries[0].output,
        Output::Unavailable(Unavailable::Capacity)
    );
    assert_eq!(entries[1].output.text(), Some(""));
    assert!(document.search("abc").is_empty());
    assert_eq!(document.gaps().evicted_commands, 2);
    let reference = entries[1].reference;
    document.clear();
    assert_eq!(document.resolve(reference), None);
    assert_eq!(document.retained_bytes(), 0);
    Ok(())
}

#[test]
fn privacy_taints_whole_command_and_prevents_later_screen_disclosure() -> Result<()> {
    let mut session = session(Options {
        capture_screens: true,
        ..Options::default()
    })?;
    session.feed(b"\x1b]133;C\x07visible")?;
    session.set_document_capture(false);
    session.feed(b"secret")?;
    session.set_document_capture(true);
    session.feed(b"\x1b]133;D\x07\r\n\x1b]133;C\x07public\x1b]133;D\x07")?;
    let document = session.stop_document().unwrap();
    let entries: Vec<_> = document.commands().collect();
    assert_eq!(entries[0].output, Output::Unavailable(Unavailable::Privacy));
    assert!(matches!(
        entries[1].screen,
        Screen::Unavailable(Unavailable::Privacy)
    ));
    assert_eq!(entries[1].output.text(), Some("public"));
    assert!(!String::from_utf8(document.to_json()?)?.contains("secret"));
    assert!(document.search("secret").is_empty());
    Ok(())
}

#[test]
fn missing_boundaries_reset_and_exit_remain_unconfirmed() -> Result<()> {
    let mut session = session(Options::default())?;
    session.feed(b"\x1b]133;D\x07\x1b]133;C\x07unfinished\x1b]133;A\x07\x1b]133;C\x07reset\x1bc\x1b]133;C\x07exit")?;
    session
        .document_effects()
        .borrow_mut()
        .apply_intelligence(Event::Exited(7));
    let document = session.stop_document().unwrap();
    let entries: Vec<_> = document.commands().collect();
    assert_eq!(
        entries[0].output,
        Output::Unavailable(Unavailable::MissingStart)
    );
    assert_eq!(entries[1].boundary, Boundary::Prompt);
    assert_eq!(entries[2].boundary, Boundary::Reset);
    assert_eq!(entries[3].boundary, Boundary::ProcessExit);
    assert!(entries[1..].iter().all(|entry| entry.exit_code.is_none()
        && entry.output == Output::Unavailable(Unavailable::MissingCompletion)));
    assert_eq!(document.gaps().resets, 1);
    Ok(())
}

#[test]
fn real_recording_replay_keeps_stream_order_and_unicode_literal_ranges() -> Result<()> {
    let mut source = Session::replay(SessionOptions::default())?;
    source.start_recording(crate::recording::Options::default())?;
    source.feed(b"\x1b]633;C\x1b\\")?;
    source.feed("héllo héllo".as_bytes())?;
    source.feed(b"\x1b]633;D;0\x1b")?;
    source.feed(b"\\\r\x1b[2K\x1b]133;C\x07last\x1b]133;D;1\x07")?;
    let recording = source.stop_recording().unwrap();
    let document = Document::from_recording(
        &recording,
        SessionOptions::default(),
        Options {
            capture_screens: true,
            ..Options::default()
        },
    )?;
    let entries: Vec<_> = document.commands().collect();
    assert_eq!(entries[0].output.text(), Some("héllo héllo"));
    assert_eq!(entries[1].output.text(), Some("last"));
    let hits = document.search("héllo");
    assert_eq!(
        hits.iter().map(|hit| hit.range.clone()).collect::<Vec<_>>(),
        vec![0..6, 7..13]
    );
    assert!(
        entries[0]
            .restore_screen(SessionOptions::default())?
            .is_some()
    );
    Ok(())
}

#[test]
fn opt_in_does_not_backfill_and_document_ids_do_not_alias() -> Result<()> {
    let mut session = Session::replay(SessionOptions::default())?;
    session.feed(b"\x1b]133;C\x07prior")?;
    assert!(session.document().is_none());
    session.start_document(Options::default())?;
    session.feed(b"later\x1b]133;D\x07")?;
    let first = session.stop_document().unwrap();
    assert!(first.gaps().started_mid_command);
    let reference = first.commands().next().unwrap().reference;
    assert_eq!(
        first.command(reference).unwrap().output,
        Output::Unavailable(Unavailable::MissingStart)
    );
    session.start_document(Options::default())?;
    session.feed(b"\r\n\x1b]133;C\x07new\x1b]133;D\x07")?;
    assert!(session.document().unwrap().command(reference).is_none());
    Ok(())
}

#[test]
fn zero_payload_budget_keeps_empty_output_and_marks_screen_unavailable() -> Result<()> {
    let mut session = session(Options {
        max_bytes: 0,
        capture_screens: true,
        ..Options::default()
    })?;
    session.feed(b"\x1b]133;C\x07\x1b]133;D\x07\x1b]133;C\x07x\x1b]133;D\x07")?;
    let document = session.stop_document().unwrap();
    let entries: Vec<_> = document.commands().collect();
    assert_eq!(entries[0].output.text(), Some(""));
    assert_eq!(
        entries[1].output,
        Output::Unavailable(Unavailable::Capacity)
    );
    assert!(
        entries
            .iter()
            .all(|entry| matches!(entry.screen, Screen::Unavailable(Unavailable::Capacity)))
    );
    assert_eq!(document.retained_bytes(), 0);
    Ok(())
}

#[test]
fn recording_document_rejects_invalid_recording_before_replay() -> Result<()> {
    let mut session = Session::replay(SessionOptions::default())?;
    session.start_recording(crate::recording::Options::default())?;
    let recording = session.stop_recording().unwrap();
    let mut wire = serde_json::to_value(&recording)?;
    wire["version"] = serde_json::json!(999);
    let invalid = serde_json::from_value(wire)?;
    assert!(
        Document::from_recording(&invalid, SessionOptions::default(), Options::default()).is_err()
    );
    Ok(())
}
