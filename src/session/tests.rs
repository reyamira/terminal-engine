use super::*;
use crate::{GestureInput, KeyAction, KeyInput, MouseInput, PhysicalKey, Theme, input};
use libghostty_vt::mode::Mode;

fn keyboard_event(
    action: KeyAction,
    key: PhysicalKey,
    modifiers: u32,
    text: &str,
    unshifted: Option<char>,
) -> KeyInput {
    KeyInput {
        action,
        physical_key: key,
        modifiers,
        consumed_modifiers: 0,
        unshifted_codepoint: unshifted,
        text: text.into(),
        composing: false,
    }
}

#[test]
fn keyboard_preserves_layout_text_and_clears_reused_event_state() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    session
        .encode_key(keyboard_event(
            KeyAction::Press,
            PhysicalKey::Y,
            2,
            "z",
            Some('z'),
        ))
        .unwrap();
    assert_eq!(session.encoded, b"\x1a");
    let mut shifted = keyboard_event(KeyAction::Press, PhysicalKey::Digit1, 1, "!", Some('1'));
    shifted.consumed_modifiers = 1;
    session.encode_key(shifted).unwrap();
    assert_eq!(session.encoded, b"!");
    let mut composing = keyboard_event(KeyAction::Press, PhysicalKey::A, 0, "", Some('a'));
    composing.composing = true;
    session.encode_key(composing).unwrap();
    assert!(session.encoded.is_empty());
    // Reused native events must not retain text, modifiers, or codepoints.
    session
        .encode_key(input::agent_key("ctrl+c").unwrap())
        .unwrap();
    assert_eq!(session.encoded, b"\x03");
    session
        .encode_key(input::agent_key("enter").unwrap())
        .unwrap();
    assert_eq!(session.encoded, b"\r");
    session
        .encode_key(keyboard_event(
            KeyAction::Press,
            PhysicalKey::ShiftLeft,
            1,
            "",
            None,
        ))
        .unwrap();
    assert!(session.encoded.is_empty());
}

#[test]
fn keyboard_tracks_negotiated_unicode_event_reporting() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"\x1b[>31u").unwrap();
    for (action, expected) in [
        (KeyAction::Press, b"\x1b[233;;233u".as_slice()),
        (KeyAction::Repeat, b"\x1b[233;1:2;233u".as_slice()),
        (KeyAction::Release, b"\x1b[233;1:3u".as_slice()),
    ] {
        session
            .encode_key(keyboard_event(
                action,
                PhysicalKey::Unidentified,
                0,
                "é",
                Some('é'),
            ))
            .unwrap();
        assert_eq!(session.encoded, expected);
    }
    session.feed(b"\x1b[<u").unwrap();
    session
        .encode_key(keyboard_event(
            KeyAction::Release,
            PhysicalKey::Unidentified,
            0,
            "é",
            Some('é'),
        ))
        .unwrap();
    assert!(session.encoded.is_empty());
}

#[test]
fn keyboard_rejects_invalid_identity_and_committed_text() {
    for invalid in [
        json!({"action":"press","physical_key":176}),
        json!({"action":"press","physical_key":-1}),
        json!({"action":"type","physical_key":20}),
        json!({"action":"press","physical_key":20,"unshifted_codepoint":"ab"}),
        json!({"action":"press","physical_key":20,"preedit":"a"}),
    ] {
        assert!(serde_json::from_value::<KeyInput>(invalid).is_err());
    }
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    for text in ["\0", "\n", "\u{7f}", "valid\ninvalid"] {
        assert!(
            session
                .encode_key(keyboard_event(
                    KeyAction::Press,
                    PhysicalKey::Unidentified,
                    0,
                    text,
                    None
                ))
                .is_err()
        );
    }
    assert!(
        session
            .encode_key(keyboard_event(
                KeyAction::Press,
                PhysicalKey::A,
                1024,
                "a",
                Some('a')
            ))
            .is_err()
    );
}

#[test]
fn keyboard_preserves_committed_private_use_unicode() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    for character in [
        '\u{e000}',
        '\u{f700}',
        '\u{f8ff}',
        '\u{f0000}',
        '\u{10fffd}',
    ] {
        let text = character.to_string();
        assert!(crate::is_valid_key_text(&text));
        session
            .encode_key(keyboard_event(
                KeyAction::Press,
                PhysicalKey::Unidentified,
                0,
                &text,
                Some(character),
            ))
            .unwrap();
        assert_eq!(session.encoded, text.as_bytes());
    }
    session.feed(b"\x1b[>31u").unwrap();
    session
        .encode_key(keyboard_event(
            KeyAction::Press,
            PhysicalKey::Unidentified,
            0,
            "\u{f700}",
            Some('\u{f700}'),
        ))
        .unwrap();
    assert_eq!(session.encoded, b"\x1b[63232;;63232u");
    // A text commit has no physical/base key, even under report-all.
    session
        .encode_key(keyboard_event(
            KeyAction::Press,
            PhysicalKey::Unidentified,
            0,
            "\u{f700}é",
            None,
        ))
        .unwrap();
    assert_eq!(session.encoded, "\u{f700}é".as_bytes());
}

fn encoded_mouse<'a>(
    session: &'a mut Session,
    action: &str,
    button: &str,
    column: u32,
    fraction: f64,
) -> &'a [u8] {
    let buttons = session
        .prepare_mouse(
            MouseInput {
                action: action.into(),
                button: button.into(),
                column,
                row: 0,
                column_fraction: fraction,
                row_fraction: 0.5,
                modifiers: 0,
            },
            session.mouse_buttons,
        )
        .unwrap();
    session.encode_mouse().unwrap();
    session.mouse_buttons = buttons;
    &session.encoded
}

#[test]
fn mouse_motion_follows_native_cell_and_pixel_protocols() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        cell_width: 10,
        cell_height: 20,
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"\x1b[?1003h\x1b[?1006h").unwrap();
    #[cfg(feature = "gpu-experiment")]
    assert!(libghostty_vt::offscreen::mouse_motion_tracking(&session.terminal).unwrap());
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 0, 0.1),
        b"\x1b[<35;1;1M"
    );
    assert!(encoded_mouse(&mut session, "move", "none", 0, 0.2).is_empty());
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 1, 0.1),
        b"\x1b[<35;2;1M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "press", "left", 1, 0.1),
        b"\x1b[<0;2;1M"
    );
    assert!(encoded_mouse(&mut session, "move", "left", 1, 0.2).is_empty());
    assert_eq!(
        encoded_mouse(&mut session, "move", "left", 2, 0.1),
        b"\x1b[<32;3;1M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "release", "left", 2, 0.1),
        b"\x1b[<0;3;1m"
    );
    session.feed(b"\x1b[?1016h").unwrap();
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 0, 0.1),
        b"\x1b[<35;1;10M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 0, 0.2),
        b"\x1b[<35;2;10M"
    );
    // Mode bits can retain ANY_MOUSE when a later button-mode request takes effect.
    session.feed(b"\x1b[?1003h\x1b[?1002h\x1b[?1006h").unwrap();
    #[cfg(feature = "gpu-experiment")]
    assert!(!libghostty_vt::offscreen::mouse_motion_tracking(&session.terminal).unwrap());
    assert!(encoded_mouse(&mut session, "move", "none", 0, 0.1).is_empty());
    assert_eq!(
        encoded_mouse(&mut session, "press", "left", 0, 0.1),
        b"\x1b[<0;1;1M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "move", "left", 1, 0.1),
        b"\x1b[<32;2;1M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "release", "left", 1, 0.1),
        b"\x1b[<0;2;1m"
    );
    session.feed(b"\x1b[?1003h").unwrap();
    #[cfg(feature = "gpu-experiment")]
    assert!(libghostty_vt::offscreen::mouse_motion_tracking(&session.terminal).unwrap());
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 0, 0.1),
        b"\x1b[<35;1;1M"
    );
}

fn selection_gesture(action: &str, column: i32, clicks: u8) -> GestureInput {
    GestureInput {
        action: action.into(),
        column,
        row: 0,
        column_fraction: 0.5,
        row_fraction: 0.5,
        click_count: clicks,
        modifiers: 0,
    }
}

#[test]
fn configured_gestures_use_native_word_boundaries_and_click_behaviors() {
    use crate::SelectionBehavior;
    let mut session = Session::replay(SessionOptions {
        columns: 30,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"alpha#beta tail").unwrap();
    session
        .set_gesture_options(GestureOptions {
            multi_click_interval_ms: 800,
            multi_click_distance_px: Some(0.0),
            word_boundary_codepoints: Some(vec!['#', ' ']),
            single_click: SelectionBehavior::Word,
            double_click: SelectionBehavior::Line,
            triple_click: SelectionBehavior::Word,
        })
        .unwrap();
    assert_eq!(
        session.gesture(selection_gesture("press", 7, 1)).unwrap(),
        "beta"
    );
    assert_eq!(
        session.gesture(selection_gesture("drag", 13, 1)).unwrap(),
        "beta tail"
    );
    session
        .gesture(selection_gesture("release", 13, 1))
        .unwrap();
    // A different cell is outside the configured zero-distance click sequence.
    assert_eq!(
        session.gesture(selection_gesture("press", 2, 1)).unwrap(),
        "alpha"
    );
    session.gesture(selection_gesture("release", 2, 1)).unwrap();
    assert_eq!(
        session.gesture(selection_gesture("press", 7, 2)).unwrap(),
        "alpha#beta tail"
    );
    session.gesture(selection_gesture("release", 7, 2)).unwrap();
    assert_eq!(
        session.gesture(selection_gesture("press", 7, 3)).unwrap(),
        "beta"
    );
    session.gesture(selection_gesture("release", 7, 3)).unwrap();
    session
        .set_gesture_options(GestureOptions::default())
        .unwrap();
    assert_eq!(session.selection_text().unwrap(), "beta");
    assert!(
        session
            .gesture(selection_gesture("press", 7, 1))
            .unwrap()
            .is_empty()
    );
    let previous = session.gesture_options().clone();
    for options in [
        GestureOptions {
            multi_click_distance_px: Some(f64::NAN),
            ..GestureOptions::default()
        },
        GestureOptions {
            multi_click_distance_px: Some(-1.0),
            ..GestureOptions::default()
        },
        GestureOptions {
            multi_click_interval_ms: u64::MAX,
            ..GestureOptions::default()
        },
    ] {
        assert!(session.set_gesture_options(options).is_err());
        assert_eq!(session.gesture_options(), &previous);
    }
}

#[test]
fn clipboard_opt_out_denies_osc_without_disabling_explicit_paste_or_selection() {
    struct Capture(Rc<RefCell<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl HostTransport for Capture {
        fn resize(&mut self, _: PtySize) -> std::io::Result<()> {
            Ok(())
        }
    }
    let captured = Rc::new(RefCell::new(Vec::new()));
    let options = SessionOptions {
        clipboard_read: false,
        clipboard_write: false,
        ..SessionOptions::default()
    };
    let effects = Rc::new(RefCell::new(vt::Effects::new(&options).unwrap()));
    let mut terminal = Terminal::new(20, 3).unwrap();
    vt::configure(&mut terminal, &options).unwrap();
    vt::callbacks(
        &mut terminal,
        &effects,
        Rc::new(Outbound::Attached {
            host: RefCell::new(Box::new(Capture(captured.clone()))),
            exit: std::cell::Cell::new(None),
        }),
    )
    .unwrap();
    terminal.vt_write(concat!(
        "\x1b]52;c;?\x1b\\",
        "\x1b]52;p;c2VjcmV0\x1b\\",
        "\x1b]5522;type=read:loc=primary:id=r:name=cHJpdmF0ZQ==:pw=c2VjcmV0;dGV4dC9wbGFpbg==\x1b\\",
        "\x1b]5522;type=read:id=l;Lg==\x1b\\",
        "\x1b]5522;type=write:id=w\x1b\\",
        "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;c2VjcmV0\x1b\\",
        "\x1b]5522;type=wdata\x1b\\",
    ).as_bytes());
    let replies = std::mem::take(&mut *captured.borrow_mut());
    assert_eq!(
        replies,
        concat!(
            "\x1b]52;c;\x1b\\",
            "\x1b]5522;type=read:status=EPERM:id=r\x1b\\",
            "\x1b]5522;type=read:status=EPERM:id=l\x1b\\",
            "\x1b]5522;type=write:status=EPERM:id=w\x1b\\",
        )
        .as_bytes()
    );
    let events = effects.borrow_mut().events(0).unwrap();
    assert_eq!(events.events.len(), 5);
    assert!(
        events
            .events
            .iter()
            .all(|event| event.kind == "clipboard_request" && event.data["status"] == "denied")
    );
    assert_eq!(
        events.events[1].data,
        json!({
            "operation":"write", "location":"primary", "status":"denied", "mime_count":1, "bytes":6,
        })
    );
    assert_eq!(events.events[2].data["location"], "primary");
    assert_eq!(events.events[3].data["list"], true);
    let metadata = serde_json::to_string(&events).unwrap();
    for private in [
        "secret",
        "private",
        "c2VjcmV0",
        "name",
        "password",
        "text/plain",
    ] {
        assert!(!metadata.contains(private), "{metadata}");
    }
    // Agent paste is supplied text, not a host clipboard action or a one-time grant.
    terminal.vt_write(b"\x1b[?5522h\x1b[?2004h");
    vt::paste(&mut terminal, &effects, |writer| {
        writer.write_all(b"supplied")
    })
    .unwrap();
    assert_eq!(
        std::mem::take(&mut *captured.borrow_mut()),
        b"\x1b[200~supplied\x1b[201~"
    );
    terminal.vt_write(b"local selection");
    assert_eq!(
        format_selection(&terminal, terminal.select_all().unwrap(), Format::Plain).unwrap(),
        "local selection"
    );
    // Explicit actions neither enable OSC requests nor consume their denial policy.
    terminal.vt_write(b"\x1b]52;c;?\x1b\\");
    assert_eq!(
        std::mem::take(&mut *captured.borrow_mut()),
        b"\x1b]52;c;\x1b\\"
    );
    assert!(!effects.borrow().clipboard_read);
    assert!(!effects.borrow().clipboard_write);
}

#[test]
fn host_events_preserve_notification_progress_and_payloads() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    session
        .feed(b"\x1b]9;hello\x07\x1b]777;notify;Build;complete\x07\x1b]9;\xff\x07")
        .unwrap();
    for sequence in [
        b"\x1b]9;4;1;42\x07".as_slice(),
        b"\x1b]9;4;2;17\x07".as_slice(),
        b"\x1b]9;4;3\x07".as_slice(),
        b"\x1b]9;4;4;80\x07".as_slice(),
        b"\x1b]9;4;0\x07".as_slice(),
    ] {
        session.feed(sequence).unwrap();
    }
    let events = session.events(0).unwrap();
    let notifications: Vec<_> = events
        .events
        .iter()
        .filter(|event| event.kind == "notification")
        .collect();
    assert_eq!(notifications.len(), 3);
    assert_eq!(
        notifications[0].data,
        json!({"title":"","body":"hello","truncated":false})
    );
    assert_eq!(
        notifications[1].data,
        json!({"title":"Build","body":"complete","truncated":false})
    );
    assert_eq!(notifications[2].data["body"], "\u{fffd}");
    let progress: Vec<_> = events
        .events
        .iter()
        .filter(|event| event.kind == "progress")
        .map(|event| &event.data)
        .collect();
    assert_eq!(
        progress,
        [
            &json!({"state":"set","progress":42}),
            &json!({"state":"error","progress":17}),
            &json!({"state":"indeterminate","progress":null}),
            &json!({"state":"pause","progress":80}),
            &json!({"state":"remove","progress":null}),
        ]
    );
    session
        .feed(format!("\x1b]9;{}\x07", "n".repeat(1500)).as_bytes())
        .unwrap();
    let batch = session.events(events.next_sequence).unwrap();
    let notification = batch
        .events
        .iter()
        .find(|event| event.kind == "notification")
        .unwrap();
    assert_eq!(notification.data["body"].as_str().unwrap().len(), 1500);
    assert_eq!(notification.data["truncated"], false);
}

#[test]
fn unchanged_geometry_preserves_synchronized_output() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        cell_width: 10,
        cell_height: 20,
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"retained\x1b[?2026h").unwrap();
    let revision = session.revision();
    session.resize(20, 3, 10, 20).unwrap();
    assert!(session.terminal.mode(Mode::SYNC_OUTPUT).unwrap());
    assert_eq!(session.revision(), revision);
    // Pixel-only changes are real terminal resizes, even when the grid is unchanged.
    session.resize(20, 3, 11, 21).unwrap();
    assert!(!session.terminal.mode(Mode::SYNC_OUTPUT).unwrap());
    assert_eq!(session.terminal.width_px().unwrap(), 220);
    assert_eq!(session.terminal.height_px().unwrap(), 63);
    assert!(
        session
            .read("screen", "plain")
            .unwrap()
            .contains("retained")
    );
}

#[test]
fn prompt_redraw_capability_keeps_width_resize_from_reflowing_stale_prompts() {
    for (marker, redraw) in [
        ("\x1b]133;A\x07", false),
        ("\x1b]133;A;redraw=0\x07", false),
        ("\x1b]133;A;redraw=1\x07", true),
    ] {
        let mut session = Session::replay(SessionOptions {
            columns: 20,
            rows: 6,
            ..SessionOptions::default()
        })
        .unwrap();
        session.feed(b"output\r\n").unwrap();
        session.feed(marker.as_bytes()).unwrap();
        session
            .feed(b"prompt-width=123456\r\n> \x1b]133;B\x07echo")
            .unwrap();
        session.resize(10, 6, 10, 20).unwrap();
        let text = session.read("screen", "plain").unwrap();
        assert!(text.contains("output"), "{text:?}");
        if redraw {
            assert!(
                !text.contains("prompt-width") && !text.contains("echo"),
                "{text:?}"
            );
        } else {
            assert!(
                text.contains("prompt-width=123456") && text.contains("> echo"),
                "{text:?}"
            );
        }
    }
}

#[cfg(feature = "pty")]
fn ended_session() -> Session {
    let mut session = Session::spawn(SessionOptions {
        shell: Some("/bin/true".into()),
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

#[cfg(feature = "pty")]
#[test]
fn explicit_paste_rejects_reader_triggered_exit_without_discarding_input_as_a_report() {
    for bracketed in [false, true] {
        let (tx, mut rx) = crate::pty::input::channel().unwrap();
        let exit = Arc::new(std::sync::atomic::AtomicI32::new(-1));
        let options = SessionOptions::default();
        let effects = Rc::new(RefCell::new(vt::Effects::new(&options).unwrap()));
        let mut terminal = Terminal::new(20, 3).unwrap();
        vt::configure(&mut terminal, &options).unwrap();
        vt::callbacks(
            &mut terminal,
            &effects,
            Rc::new(Outbound::Owned(tx, exit.clone())),
        )
        .unwrap();
        terminal.set_mode(Mode::BRACKETED_PASTE, bracketed).unwrap();
        vt::paste(&mut terminal, &effects, |writer| {
            writer.write_all(b"first\nsecond")
        })
        .unwrap();
        let output: Vec<u8> = std::iter::from_fn(|| rx.next_chunk().unwrap())
            .flatten()
            .collect();
        let expected: &[u8] = if bracketed {
            b"\x1b[200~first\nsecond\x1b[201~"
        } else {
            b"first\rsecond"
        };
        assert_eq!(output, expected);
        let error = vt::paste(&mut terminal, &effects, |writer| {
            // Model exit after Session's initial live check but before native output.
            exit.store(0, Ordering::Release);
            writer.write_all(b"must not run")
        })
        .unwrap_err()
        .to_string();
        assert_eq!(error, "shell has exited");
        assert!(rx.next_chunk().unwrap().is_none());
        // The explicit context must end even when its callback rejects output.
        terminal.vt_write(b"\x1b[5n");
        assert!(effects.borrow().reply_error.is_none());
        assert!(rx.next_chunk().unwrap().is_none());
    }
}
