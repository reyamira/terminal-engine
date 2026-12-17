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
    assert_eq!(document.search("second").next().unwrap().range, 0..6);
    assert_eq!(
        document.resolve(document.search("first").next().unwrap().reference),
        Some("first")
    );
    assert!(document.search("").next().is_none());
    assert!(document.search("First").next().is_none());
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
    assert!(document.search("abc").next().is_none());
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
    assert!(document.search("secret").next().is_none());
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
        hits.map(|hit| hit.range).collect::<Vec<_>>(),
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

#[test]
fn resumed_capture_never_uses_private_cells_as_new_output() -> Result<()> {
    for chunk_size in [1, 3, usize::MAX] {
        for (private, output) in [
            (
                b"secret".as_slice(),
                b"\r\x1b]133;C\x07\x1b[6C\x1b]133;D\x07".as_slice(),
            ),
            (
                b"\x1b[3;1Hsecret\x1b[1;1H",
                b"\x1b]133;C\x07\x1b[3;1H\x1b[6C\x1b]133;D\x07",
            ),
            (b"secret", b"\r\x1b]133;C\x07x\x1b[5C\x1b]133;D\x07"),
            (
                b"\x1b[2;1Hsecret\x1b[1;1H",
                b"\x1b]133;C\x07\x1b[M\x1b[6C\x1b]133;D\x07",
            ),
            (b"[3C", b"\r\x1b]133;C\x07\x1b]0;title\x1b[3C\x1b]133;D\x07"),
        ] {
            let mut session = session(Options::default())?;
            session.set_document_capture(false);
            session.feed(private)?;
            session.set_document_capture(true);
            for chunk in output.chunks(chunk_size.min(output.len())) {
                session.feed(chunk)?;
            }
            let document = session.stop_document().unwrap();
            assert_eq!(
                document.commands().next().unwrap().output,
                Output::Unavailable(Unavailable::Privacy)
            );
            assert!(document.search("secret").next().is_none());
            assert!(!String::from_utf8(document.to_json()?)?.contains("secret"));
        }
    }
    Ok(())
}

#[test]
fn resumed_plain_output_survives_fragmented_markers_utf8_and_crlf() -> Result<()> {
    for chunk_size in [1, 2, usize::MAX] {
        for protocol in [133, 633] {
            let mut session = session(Options::default())?;
            session.set_document_capture(false);
            session.feed(b"secret")?;
            session.set_document_capture(true);
            let output =
                format!("\r\n\x1b]{protocol};C\x1b\\héllo\r\nworld\x1b]{protocol};D;0\x1b\\");
            for chunk in output.as_bytes().chunks(chunk_size.min(output.len())) {
                session.feed(chunk)?;
            }
            let document = session.stop_document().unwrap();
            assert_eq!(
                document.commands().next().unwrap().output.text(),
                Some("héllo\nworld")
            );
            assert!(!String::from_utf8(document.to_json()?)?.contains("secret"));
        }
    }
    Ok(())
}

#[test]
fn resumed_evidence_obeys_output_capacity() -> Result<()> {
    let mut session = session(Options {
        max_output_bytes: 3,
        ..Options::default()
    })?;
    session.set_document_capture(false);
    session.feed(b"secret")?;
    session.set_document_capture(true);
    session.feed(b"\r\n\x1b]133;C\x07four\x1b]133;D\x07")?;
    assert_eq!(
        session
            .stop_document()
            .unwrap()
            .commands()
            .next()
            .unwrap()
            .output,
        Output::Unavailable(Unavailable::Capacity)
    );
    Ok(())
}

#[test]
fn recording_mid_command_preserves_gap_through_completion_or_exit() -> Result<()> {
    for (protocol, exit) in [(133, false), (633, false), (133, true), (633, true)] {
        let mut source = Session::replay(SessionOptions::default())?;
        source.feed(format!("\x1b]{protocol};C\x07before").as_bytes())?;
        source.start_recording(crate::recording::Options::default())?;
        if exit {
            source
                .document_effects()
                .borrow_mut()
                .recording
                .as_mut()
                .unwrap()
                .exited(7);
        } else {
            source.feed(format!("after\x1b]{protocol};D;0\x07").as_bytes())?;
        }
        let recording = source.stop_recording().unwrap();
        let document =
            Document::from_recording(&recording, SessionOptions::default(), Options::default())?;
        assert!(document.gaps().started_mid_command);
        assert!(!document.gaps().initial_state_unknown);
        let command = document.commands().next().unwrap();
        assert_eq!(
            command.boundary,
            if exit {
                Boundary::ProcessExit
            } else {
                Boundary::Completed
            }
        );
        assert_eq!(
            command.output,
            Output::Unavailable(Unavailable::MissingStart)
        );
        assert_eq!(document.commands().len(), 1);
    }
    Ok(())
}

#[test]
fn legacy_recording_checkpoint_reports_unknown_initial_command_state() -> Result<()> {
    let mut source = Session::replay(SessionOptions::default())?;
    source.feed(b"\x1b]133;C\x07before")?;
    source.start_recording(crate::recording::Options::default())?;
    source.feed(b"after\x1b]133;D\x07")?;
    let recording = source.stop_recording().unwrap();
    for without_continuation in [false, true] {
        let mut wire: serde_json::Value = serde_json::from_slice(&recording.to_json()?)?;
        let checkpoint = wire["checkpoints"][0].as_object_mut().unwrap();
        if without_continuation {
            checkpoint.remove("continuation");
        } else {
            checkpoint["continuation"]["version"] = serde_json::json!(1);
            checkpoint
                .get_mut("continuation")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("shell");
        }
        let recording = crate::recording::Recording::from_json(&serde_json::to_vec(&wire)?)?;
        let document =
            Document::from_recording(&recording, SessionOptions::default(), Options::default())?;
        assert!(document.gaps().initial_state_unknown);
        assert_eq!(
            document.commands().next().unwrap().output,
            Output::Unavailable(Unavailable::MissingStart)
        );
    }
    Ok(())
}

#[test]
fn cursor_return_after_output_is_not_an_empty_document_command() -> Result<()> {
    let mut session = session(Options::default())?;
    session.feed(b"\x1b]133;C\x07hello\r\x1b]133;D\x07\x1b]133;C\x07\r\x1b]133;D\x07")?;
    let document = session.stop_document().unwrap();
    let mut commands = document.commands();
    assert_eq!(
        commands.next().unwrap().output,
        Output::Unavailable(Unavailable::GridUnavailable)
    );
    assert_eq!(commands.next().unwrap().output.text(), Some(""));
    Ok(())
}

#[test]
fn capture_opt_in_excludes_all_existing_ancestors_even_at_an_idle_child_prompt() -> Result<()> {
    for child_active in [false, true] {
        let mut session = Session::replay(SessionOptions::default())?;
        session.feed(
            concat!(
                "\x1b]133;C\x07root-secret\r\n",
                "\x1b]3008;start=outer;type=shell\x07",
                "\x1b]133;C\x07outer-secret\r\n",
                "\x1b]3008;start=inner;type=shell\x07\x1b]133;A\x07",
            )
            .as_bytes(),
        )?;
        if child_active {
            session.feed(b"\x1b]133;C\x07inner-secret\r\n")?;
        }
        session.start_document(Options::default())?;
        if child_active {
            session.feed(b"\x1b]133;D;0\x07")?;
        }
        session.feed(
            concat!(
                "\x1b]3008;end=inner\x07outer-after\r\n\x1b]133;D;0\x07",
                "\x1b]3008;end=outer\x07root-after\r\n\x1b]133;D;0\x07",
                "\r\n\x1b]133;C\x07public\x1b]133;D;0\x07",
            )
            .as_bytes(),
        )?;
        let document = session.stop_document().unwrap();
        assert!(document.gaps().started_mid_command);
        let entries: Vec<_> = document.commands().collect();
        assert_eq!(entries.len(), if child_active { 4 } else { 3 });
        for entry in &entries[..entries.len() - 1] {
            assert_eq!(entry.output, Output::Unavailable(Unavailable::MissingStart));
        }
        assert_eq!(entries.last().unwrap().output.text(), Some("public"));
        assert!(document.search("secret").next().is_none());
        assert!(!String::from_utf8(document.to_json()?)?.contains("secret"));
    }
    Ok(())
}

#[test]
fn privacy_pause_taints_suspended_commands_at_an_idle_nested_prompt() -> Result<()> {
    let mut session = session(Options::default())?;
    session.feed(
        concat!(
            "\x1b]133;C\x07root\r\n",
            "\x1b]3008;start=outer;type=shell\x07",
            "\x1b]133;C\x07outer\r\n",
            "\x1b]3008;start=inner;type=shell\x07\x1b]133;A\x07",
        )
        .as_bytes(),
    )?;
    session.set_document_capture(false);
    session.feed(b"secret\r\n")?;
    session.set_document_capture(true);
    session.feed(
        concat!(
            "\x1b]3008;end=inner\x07outer-after\r\n\x1b]133;D;0\x07",
            "\x1b]3008;end=outer\x07root-after\r\n\x1b]133;D;0\x07",
            "\r\n\x1b]133;C\x07public\x1b]133;D;0\x07",
        )
        .as_bytes(),
    )?;
    let document = session.stop_document().unwrap();
    let entries: Vec<_> = document.commands().collect();
    assert_eq!(entries[0].output, Output::Unavailable(Unavailable::Privacy));
    assert_eq!(entries[1].output, Output::Unavailable(Unavailable::Privacy));
    assert_eq!(entries[2].output.text(), Some("public"));
    assert!(!String::from_utf8(document.to_json()?)?.contains("secret"));
    Ok(())
}

#[test]
fn context_closure_documents_every_unfinished_nested_command_immediately() -> Result<()> {
    for close_outer in [false, true] {
        let mut session = session(Options::default())?;
        session.feed(
            concat!(
                "\x1b]133;C\x07root\r\n",
                "\x1b]3008;start=outer;type=shell\x07",
                "\x1b]133;C\x07outer\r\n",
                "\x1b]3008;start=inner;type=shell\x07",
                "\x1b]133;C\x07inner\r\n",
            )
            .as_bytes(),
        )?;
        let inner = session.active_command().unwrap();
        let outer = session.command(inner.parent_id.unwrap()).unwrap();
        let root = session.command(outer.parent_id.unwrap()).unwrap();
        session.feed(if close_outer {
            b"\x1b]3008;end=outer\x07"
        } else {
            b"\x1b]3008;end=inner\x07"
        })?;
        {
            let document = session.document().unwrap();
            let entries: Vec<_> = document.commands().collect();
            assert_eq!(entries.len(), if close_outer { 2 } else { 1 });
            assert!(entries.iter().any(|entry| entry.command_id == inner.id.0));
            if close_outer {
                assert!(entries.iter().any(|entry| entry.command_id == outer.id.0));
            }
            assert!(entries.iter().all(|entry| {
                entry.boundary == Boundary::ContextExit
                    && entry.exit_code.is_none()
                    && entry.output == Output::Unavailable(Unavailable::MissingCompletion)
            }));
        }
        assert_eq!(
            session.active_command().unwrap().id,
            if close_outer { root.id } else { outer.id },
        );
        if !close_outer {
            session.feed(b"\x1b]3008;end=outer\x07")?;
        }
        session.feed(b"\x1b]133;D;7\x07")?;
        let document = session.stop_document().unwrap();
        assert_eq!(document.commands().len(), 3);
        let completed = document.commands().next_back().unwrap();
        assert_eq!(completed.command_id, root.id.0);
        assert_eq!(completed.boundary, Boundary::Completed);
        assert_eq!(completed.exit_code, Some(7));
    }
    Ok(())
}
