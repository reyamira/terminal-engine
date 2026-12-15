use super::super::*;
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
