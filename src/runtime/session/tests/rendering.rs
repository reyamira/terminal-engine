use super::super::*;
use crate::Theme;
use libghostty_vt::mode::Mode;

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
    assert!(session.screen_text().unwrap().contains("retained"));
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
        let text = session.screen_text().unwrap();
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

#[derive(Debug, PartialEq, Eq)]
enum ResizeAction {
    Write(Vec<u8>),
    Resize(crate::PtySize),
}

#[derive(Clone, Default)]
struct ResizeHost(std::rc::Rc<std::cell::RefCell<Vec<ResizeAction>>>);

impl std::io::Write for ResizeHost {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .borrow_mut()
            .push(ResizeAction::Write(bytes.to_vec()));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl crate::HostTransport for ResizeHost {
    fn resize(&mut self, size: crate::PtySize) -> std::io::Result<()> {
        self.0.borrow_mut().push(ResizeAction::Resize(size));
        if size.columns > 100 {
            return Err(std::io::Error::other("resize rejected"));
        }
        Ok(())
    }
}

fn capture_resize_actions(
    session: &mut Session,
) -> std::rc::Rc<std::cell::RefCell<Vec<ResizeAction>>> {
    let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let captured = actions.clone();
    session
        .effects
        .borrow_mut()
        .stream
        .start(
            crate::stream::Options {
                input: false,
                replies: true,
                delivery: false,
            },
            move |event: crate::stream::Event<'_>| {
                let action = match event.data {
                    crate::stream::Data::Reply(bytes) => ResizeAction::Write(bytes.to_vec()),
                    crate::stream::Data::Resize(size) => ResizeAction::Resize(size),
                    _ => return Ok(()),
                };
                captured.borrow_mut().push(action);
                Ok(())
            },
        )
        .unwrap();
    actions
}

#[test]
fn attached_resize_orders_queries_transport_and_immediate_report() {
    let host = ResizeHost::default();
    let mut session = Session::attach(
        SessionOptions {
            columns: 20,
            rows: 3,
            cell_width: 10,
            cell_height: 20,
            ..SessionOptions::default()
        },
        host.clone(),
    )
    .unwrap();
    session.feed(b"\x1b[?2048h").unwrap();
    host.0.borrow_mut().clear();
    let captured = capture_resize_actions(&mut session);

    session.feed(b"\x1b[18t").unwrap();
    session.resize(30, 4, 11, 21).unwrap();
    session.feed(b"\x1b[18t").unwrap();

    assert_eq!(
        host.0.borrow().as_slice(),
        [
            ResizeAction::Write(b"\x1b[8;3;20t".to_vec()),
            ResizeAction::Resize(crate::PtySize {
                columns: 30,
                rows: 4,
                width: 330,
                height: 84,
            }),
            ResizeAction::Write(b"\x1b[48;4;30;84;330t".to_vec()),
            ResizeAction::Write(b"\x1b[8;4;30t".to_vec()),
        ]
    );
    assert_eq!(captured.borrow().as_slice(), host.0.borrow().as_slice());
}

#[test]
fn rejected_and_unchanged_resizes_preserve_native_geometry_and_reporting() {
    let host = ResizeHost::default();
    let mut session = Session::attach(
        SessionOptions {
            columns: 20,
            rows: 3,
            cell_width: 10,
            cell_height: 20,
            ..SessionOptions::default()
        },
        host.clone(),
    )
    .unwrap();
    session.feed(b"\x1b[?2048h\x1b[?2026h").unwrap();
    host.0.borrow_mut().clear();
    let captured = capture_resize_actions(&mut session);
    let revision = session.revision();

    session.resize(20, 3, 10, 20).unwrap();
    assert!(host.0.borrow().is_empty());
    assert!(session.resize(0, 3, 10, 20).is_err());
    assert!(host.0.borrow().is_empty());
    assert!(session.resize(101, 3, 10, 20).is_err());
    assert_eq!(
        host.0.borrow().as_slice(),
        [ResizeAction::Resize(crate::PtySize {
            columns: 101,
            rows: 3,
            width: 1010,
            height: 60,
        })]
    );
    assert_eq!((session.columns, session.rows), (20, 3));
    assert_eq!(session.terminal.width_px().unwrap(), 200);
    assert_eq!(session.revision(), revision);
    assert!(session.terminal.mode(Mode::SYNC_OUTPUT).unwrap());
    host.0.borrow_mut().clear();
    session.feed(b"\x1b[18t").unwrap();
    assert_eq!(
        host.0.borrow().as_slice(),
        [ResizeAction::Write(b"\x1b[8;3;20t".to_vec())]
    );
    assert_eq!(
        captured.borrow().as_slice(),
        [ResizeAction::Write(b"\x1b[8;3;20t".to_vec())]
    );
}

#[test]
fn theme_reports_follow_reply_policy_and_stream_only_accepted_replies() {
    for policy in [
        crate::ReplyPolicy::Native,
        crate::ReplyPolicy::HostManaged,
        crate::ReplyPolicy::Disabled,
    ] {
        let host = ResizeHost::default();
        let mut session = Session::attach(
            SessionOptions {
                theme: Theme {
                    background: Some(0),
                    ..Theme::default()
                },
                reply_policy: policy,
                ..SessionOptions::default()
            },
            host.clone(),
        )
        .unwrap();
        session.feed(b"\x1b[?2031h").unwrap();
        host.0.borrow_mut().clear();
        let captured = capture_resize_actions(&mut session);
        let light = Theme {
            background: Some(0xffffff),
            ..Theme::default()
        };
        session.set_theme(&light).unwrap();
        session.set_theme(&light).unwrap();
        let expected = if policy == crate::ReplyPolicy::Native {
            vec![ResizeAction::Write(b"\x1b[?997;2n".to_vec())]
        } else {
            Vec::new()
        };
        assert_eq!(host.0.borrow().as_slice(), expected.as_slice());
        assert_eq!(captured.borrow().as_slice(), expected.as_slice());
        session.finish_attached(0).unwrap();
        session
            .set_theme(&Theme {
                background: Some(0),
                ..Theme::default()
            })
            .unwrap();
        assert_eq!(host.0.borrow().as_slice(), expected.as_slice());
        assert_eq!(captured.borrow().as_slice(), expected.as_slice());
    }
}

#[cfg(feature = "pty")]
#[test]
fn owned_resize_answers_queued_queries_at_the_old_geometry() {
    use std::{
        process::Command,
        sync::{Arc, mpsc},
        time::Duration,
    };
    use web_time::Instant;

    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg(
        "stty raw -echo; \
         printf '\\033[18t'; \
         reply=$(dd bs=1 count=9 2>/dev/null); \
         if [ \"$reply\" = \"$(printf '\\033[8;3;20t')\" ]; then \
           printf 'old-size-ok\\r\\n'; \
         else printf 'old-size-wrong\\r\\n'; fi; \
         printf '\\033[18t'; \
         reply=$(dd bs=1 count=9 2>/dev/null); \
         if [ \"$reply\" = \"$(printf '\\033[8;4;30t')\" ]; then \
           printf 'new-size-ok'; \
         else printf 'new-size-wrong'; fi",
    );
    let mut session = Session::spawn_command(
        SessionOptions {
            columns: 20,
            rows: 3,
            cell_width: 10,
            cell_height: 20,
            shell_integration: false,
            ..SessionOptions::default()
        },
        command,
    )
    .unwrap();
    let (sender, receiver) = mpsc::channel();
    session.set_waker(Arc::new(move || {
        let _ = sender.send(());
    }));
    let deadline = Instant::now() + Duration::from_secs(2);
    while session.pending_output_bytes() < b"\x1b[18t".len() {
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    let queued = session.pending_output_bytes();
    session.resize(20, 3, 10, 20).unwrap();
    assert_eq!(session.pending_output_bytes(), queued);
    session.resize(30, 4, 11, 21).unwrap();
    loop {
        session.tick().unwrap();
        if !session.is_alive() && session.output_drained() {
            break;
        }
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    let text = session.screen_text().unwrap();
    assert!(text.contains("old-size-ok"), "{text:?}");
    assert!(text.contains("new-size-ok"), "{text:?}");
}

#[test]
fn default_color_changes_update_untouched_and_erased_cells() {
    let mut session = Session::replay(SessionOptions {
        columns: 3,
        rows: 2,
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"a\x1b[2;1H\x1b[41m\x1b[K").unwrap();
    session.frame().unwrap();
    // No cell is written after this, so only the color change can refresh rows.
    session.feed(b"\x1b]11;#102030\x07").unwrap();
    let frame = session.frame().unwrap();
    assert_eq!(frame.background, 0x102030);
    assert!(frame.lines[0].cells.iter().all(|cell| cell.bg == 0x102030));
    assert!(
        frame.lines[0]
            .cells
            .iter()
            .all(|cell| !cell.background_explicit)
    );
    assert!(frame.lines[1].cells.iter().all(|cell| cell.bg != 0x102030));
    assert!(
        frame.lines[1]
            .cells
            .iter()
            .all(|cell| cell.background_explicit)
    );
}
