use super::super::*;
use libghostty_vt::fmt::Format;
#[cfg(feature = "pty")]
use libghostty_vt::mode::Mode;
#[cfg(feature = "pty")]
use std::sync::{Arc, atomic::Ordering};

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
        &options,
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
            &options,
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

#[test]
fn title_policy_survives_reset_and_restore_without_disabling_other_reports() {
    #[derive(Clone, Default)]
    struct Capture(Rc<RefCell<Vec<u8>>>);
    impl io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl HostTransport for Capture {
        fn resize(&mut self, _: PtySize) -> io::Result<()> {
            Ok(())
        }
    }
    for title_report_enabled in [false, true] {
        let capture = Capture::default();
        let options = SessionOptions {
            title_report_enabled,
            clipboard_write_max_bytes: 17,
            ..SessionOptions::bounded()
        };
        let mut session = Session::attach(options.clone(), capture.clone()).unwrap();
        for reset in [false, true] {
            if reset {
                session.feed(b"\x1bc").unwrap();
            }
            capture.0.borrow_mut().clear();
            session.feed(b"\x1b]2;visible\x07\x1b[21t").unwrap();
            assert_eq!(
                capture
                    .0
                    .borrow()
                    .windows(b"visible".len())
                    .any(|w| w == b"visible"),
                title_report_enabled
            );
            capture.0.borrow_mut().clear();
            session.feed(b"\x1b[5n").unwrap();
            assert_eq!(capture.0.borrow().as_slice(), b"\x1b[0n");
            let report = session.terminal_policy().unwrap();
            assert_eq!(report.title_report_enabled, title_report_enabled);
            assert_eq!(report.clipboard.write_max_bytes, 17);
            assert!(!report.clipboard.read && !report.clipboard.write);
        }
        // Report native limits, not the original session options.
        session
            .terminal
            .set_clipboard_write_max_bytes(Some(9))
            .unwrap();
        session
            .terminal
            .set_kitty_image_storage_limit(Some(0))
            .unwrap();
        let report = session.terminal_policy().unwrap();
        assert_eq!(report.clipboard.write_max_bytes, 9);
        assert_eq!(report.images.storage_limit, Some(0));
        assert!(!report.images.file_access);
        let mut restored = Session::restore(&session.snapshot().unwrap(), options).unwrap();
        let restored_report = restored.terminal_policy().unwrap();
        assert_eq!(restored_report.title_report_enabled, title_report_enabled);
        assert_eq!(restored_report.clipboard.write_max_bytes, 17);
        let restored_bytes = Rc::new(RefCell::new(Vec::new()));
        let output = restored_bytes.clone();
        restored
            .terminal
            .on_pty_write(move |_, bytes| {
                output.borrow_mut().extend_from_slice(bytes);
            })
            .unwrap();
        restored.feed(b"\x1b]2;restored\x07\x1b[21t").unwrap();
        assert_eq!(
            restored_bytes
                .borrow()
                .windows(b"restored".len())
                .any(|w| w == b"restored"),
            title_report_enabled
        );
    }
}

#[test]
fn clipboard_transaction_limit_discards_oversize_data_before_provider_access() {
    struct Provider(Rc<RefCell<Vec<Vec<u8>>>>);
    impl crate::ClipboardProvider for Provider {
        fn read(
            &mut self,
            _: crate::ClipboardLocation,
            _: &[&[u8]],
            _: bool,
        ) -> std::result::Result<crate::ClipboardReadData, crate::ClipboardReadError> {
            Err(crate::ClipboardReadError::Unsupported)
        }
        fn write(
            &mut self,
            _: crate::ClipboardLocation,
            contents: &[crate::ClipboardContent<'_>],
        ) -> std::result::Result<(), crate::ClipboardWriteError> {
            self.0
                .borrow_mut()
                .extend(contents.iter().map(|item| item.data.to_vec()));
            Ok(())
        }
    }
    let writes = Rc::new(RefCell::new(Vec::new()));
    let mut session = Session::replay(SessionOptions {
        clipboard_write: true,
        clipboard_write_max_bytes: 3,
        ..SessionOptions::bounded()
    })
    .unwrap();
    session.set_clipboard_provider(Box::new(Provider(writes.clone())));
    session
        .feed(
            concat!(
                "\x1b]5522;type=write:id=large\x1b\\",
                "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;c2VjcmV0\x1b\\",
                "\x1b]5522;type=wdata\x1b\\",
            )
            .as_bytes(),
        )
        .unwrap();
    assert!(writes.borrow().is_empty());
    session
        .feed(
            concat!(
                "\x1b]5522;type=write:id=small\x1b\\",
                "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;YWJj\x1b\\",
                "\x1b]5522;type=wdata\x1b\\",
            )
            .as_bytes(),
        )
        .unwrap();
    assert_eq!(writes.borrow().as_slice(), [b"abc".to_vec()]);
    let report = session.terminal_policy().unwrap();
    assert!(report.clipboard.write);
    assert_eq!(report.clipboard.write_max_bytes, 3);
}
