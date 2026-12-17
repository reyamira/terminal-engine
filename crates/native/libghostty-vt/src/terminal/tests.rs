use super::*;
use crate::RenderState;
use crate::grid_ref::TrackedGridRef;
use crate::point::{self, Point};
use crate::terminal::CursorStyle;
use std::cell::RefCell;

#[test]
fn scroll_viewport_delta_prompt() {
    // Same transcript as upstream's `scroll_viewport delta_prompt` test:
    // prompts start on rows 0, 3, 6 and 9 of a 10-row history, and with
    // 2 visible rows the active area starts at row 8.
    let mut terminal = Terminal::new(80, 2).expect("terminal should initialize");
    terminal.vt_write(
        b"\x1b]133;P;k=i\x07p1\r\n\
          \x1b]133;B\x07cmd1\r\n\
          \x1b]133;C\x07out1\r\n\
          \x1b]133;P;k=i\x07p2\r\n\
          \x1b]133;B\x07cmd2\r\n\
          \x1b]133;C\x07out2\r\n\
          \x1b]133;P;k=i\x07p3\r\n\
          \x1b]133;B\x07cmd3\r\n\
          \x1b]133;C\x07out3\r\n\
          \x1b]133;P;k=i\x07p4",
    );
    let mut scroll = |scroll| {
        terminal
            .scroll_viewport(scroll)
            .expect("scroll should work");
        terminal.scrollbar().expect("scrollbar should exist").offset
    };

    // First, upstream's exact sequence.
    //
    // Counting is relative to the viewport top (row 8), so going backward
    // from the active area lands on p3, then p2. Forward returns to p3.
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(-1)), 6);
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(-1)), 3);
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(1)), 6);

    // Over-asking stops at the last matching prompt: p1 going backward
    // (from p3, so this walks past p2), and p4 going forward, which lies
    // in the active area and so is clamped to it. Zero is then a no-op.
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(isize::MIN)), 0);
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(isize::MAX)), 8);
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(0)), 8);

    // Extra steps beyond upstream's test: step back from the active area
    // to p3, check zero is a no-op away from the active area too, then
    // over-ask with ordinary counts in both directions.
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(-1)), 6);
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(0)), 6);
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(-100)), 0);
    assert_eq!(scroll(ScrollViewport::DeltaPrompt(100)), 8);
}

/// Feed `input` to a terminal configured by `setup`, returning what it
/// wrote back to the pty.
fn pty_output(setup: impl FnOnce(&mut Terminal<'_, '_>), input: &[u8]) -> Vec<u8> {
    let output = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");
    terminal
        .on_pty_write(|_term, bytes| output.borrow_mut().extend_from_slice(bytes))
        .expect("callback should register");
    setup(&mut terminal);
    terminal.vt_write(input);
    drop(terminal);
    output.into_inner()
}

/// A ground stop carries no string, so every string field is `None`.
fn ground_stop(consumed: usize) -> WriteStop {
    WriteStop {
        consumed,
        reached: Boundary::GROUND,
        kind: None,
        introducer: None,
        end: None,
        byte: None,
    }
}

#[test]
fn vt_write_until_stops_at_ground() {
    let mut terminal = Terminal::new(8, 2).expect("terminal should initialize");
    // Already at ground: ground is a state, so the call stops right away
    // and consumes nothing. Upstream zero-fills `kind`, `introducer` and
    // `end` here, which must not be read as APC / ESC / ST_ESC.
    assert!(terminal.is_vt_ground().unwrap());
    assert_eq!(
        terminal.vt_write_until(b"hello", Boundary::GROUND).unwrap(),
        Some(ground_stop(0))
    );
    assert_eq!(terminal.cursor_x().unwrap(), 0);

    // An incomplete CSI sequence is only finished, not followed.
    terminal.vt_write(b"\x1b[");
    assert!(!terminal.is_vt_ground().unwrap());
    assert_eq!(
        terminal.vt_write_until(b"31", Boundary::GROUND).unwrap(),
        None
    );
    // The count includes the byte that reaches ground.
    assert_eq!(
        terminal
            .vt_write_until(b"mhello", Boundary::GROUND)
            .unwrap(),
        Some(ground_stop(1))
    );
    assert!(terminal.is_vt_ground().unwrap());
    assert_eq!(terminal.cursor_x().unwrap(), 0);

    // The same applies to an incomplete UTF-8 sequence ("€" is E2 82 AC).
    terminal.vt_write(b"\xe2");
    assert!(!terminal.is_vt_ground().unwrap());
    assert_eq!(
        terminal
            .vt_write_until(b"\x82\xac!", Boundary::GROUND)
            .unwrap(),
        Some(ground_stop(2))
    );
    assert_eq!(terminal.cursor_x().unwrap(), 1);
}

#[test]
fn vt_write_until_finds_esc_apc() {
    // Mirrors upstream's "vt_write_until kitty apc start and end" test,
    // with plain text around the APC.
    let mut terminal = Terminal::new(8, 2).expect("terminal should initialize");
    let input = b"ab\x1b_Gi=1\x1b\\cd";
    let want = Boundary::APC_START | Boundary::APC_END;

    // The start stop covers `a`, `b`, ESC and `_`.
    let start = terminal.vt_write_until(input, want).unwrap();
    assert_eq!(
        start,
        Some(WriteStop {
            consumed: 4,
            reached: Boundary::APC_START,
            kind: Some(StringKind::Apc),
            introducer: Some(StringIntroducer::Esc),
            end: None,
            byte: Some(b'_'),
        })
    );
    let mut off = 4;
    assert_eq!(input[off], b'G');

    // The end stop consumes the content and the ESC of `ESC \`, but not
    // the backslash.
    let end = terminal.vt_write_until(&input[off..], want).unwrap();
    assert_eq!(
        end,
        Some(WriteStop {
            consumed: b"Gi=1".len() + 1,
            reached: Boundary::APC_END,
            kind: Some(StringKind::Apc),
            introducer: None,
            end: Some(StringEnd::StEsc),
            byte: Some(0x1b),
        })
    );
    off += b"Gi=1".len() + 1;
    assert_eq!(&input[off..], b"\\cd");

    // The backslash completes the terminator and the rest is plain text,
    // so no boundary is left to reach.
    assert_eq!(terminal.vt_write_until(&input[off..], want).unwrap(), None);
    assert!(terminal.is_vt_ground().unwrap());
    // Only `ab` and `cd` were printed.
    assert_eq!(terminal.cursor_x().unwrap(), 4);
}

/// Mirrors the header's DCS example: the start stop lands on `P`, so the
/// `1;2|` header follows it, and the payload runs up to the ESC of ST.
#[test]
fn vt_write_until_finds_esc_dcs() {
    let mut terminal = Terminal::new(8, 2).expect("terminal should initialize");
    let input = b"\x1bP1;2|data\x1b\\";
    let want = Boundary::DCS_START | Boundary::DCS_END;

    let start = terminal.vt_write_until(input, want).unwrap();
    assert_eq!(
        start,
        Some(WriteStop {
            consumed: 2,
            reached: Boundary::DCS_START,
            kind: Some(StringKind::Dcs),
            introducer: Some(StringIntroducer::Esc),
            end: None,
            byte: Some(b'P'),
        })
    );

    // The header and payload, then the ESC of `ESC \`.
    let end = terminal.vt_write_until(&input[2..], want).unwrap();
    assert_eq!(
        end,
        Some(WriteStop {
            consumed: b"1;2|data".len() + 1,
            reached: Boundary::DCS_END,
            kind: Some(StringKind::Dcs),
            introducer: None,
            end: Some(StringEnd::StEsc),
            byte: Some(0x1b),
        })
    );
}

#[test]
fn vt_write_until_osc_bel_end_reaches_ground() {
    // Mirrors the BEL half of upstream's "vt_write_until osc start and
    // bel end" test.
    let mut terminal = Terminal::new(8, 2).expect("terminal should initialize");
    terminal.vt_write(b"\x1b]");

    // BEL ends the string and reaches ground on the same byte, so both
    // requested flags are set.
    let stop = terminal
        .vt_write_until(b"2;title\x07x", Boundary::OSC_END | Boundary::GROUND)
        .unwrap();
    assert_eq!(
        stop,
        Some(WriteStop {
            consumed: b"2;title".len() + 1,
            reached: Boundary::OSC_END | Boundary::GROUND,
            kind: Some(StringKind::Osc),
            introducer: None,
            end: Some(StringEnd::Bel),
            byte: Some(0x07),
        })
    );
    assert!(terminal.is_vt_ground().unwrap());
    assert_eq!(terminal.title().unwrap(), b"title");
}

#[test]
fn vt_write_until_c1_ends_apc_and_starts_osc() {
    // The same byte ends an APC and starts an OSC. Only requested
    // metadata is exposed; with both flags, the ended string's kind wins.
    let input = b"\x1b_a\x9d2;t\x07";
    for (boundaries, kind, introducer, end) in [
        (
            Boundary::APC_END | Boundary::OSC_START,
            StringKind::Apc,
            Some(StringIntroducer::C1),
            Some(StringEnd::Aborted),
        ),
        (
            Boundary::OSC_START,
            StringKind::Osc,
            Some(StringIntroducer::C1),
            None,
        ),
        (
            Boundary::APC_END,
            StringKind::Apc,
            None,
            Some(StringEnd::Aborted),
        ),
    ] {
        let mut terminal = Terminal::new(8, 2).unwrap();
        assert_eq!(
            terminal.vt_write_until(input, boundaries).unwrap(),
            Some(WriteStop {
                consumed: 4,
                reached: boundaries,
                kind: Some(kind),
                introducer,
                end,
                byte: Some(0x9d),
            }),
            "{boundaries:?}"
        );
        // BEL ends the OSC, but asking only for GROUND must not expose
        // string metadata, even though the C enum fields contain zeros.
        assert_eq!(
            terminal
                .vt_write_until(&input[4..], Boundary::GROUND)
                .unwrap(),
            Some(WriteStop {
                consumed: 4,
                reached: Boundary::GROUND,
                kind: None,
                introducer: None,
                end: None,
                byte: None,
            })
        );
        assert_eq!(terminal.title().unwrap(), b"t");
    }
}

#[test]
fn cursor_at_prompt_follows_semantic_prompts() {
    let mut terminal = Terminal::new(8, 2).expect("terminal should initialize");
    assert!(!terminal.is_cursor_at_prompt().unwrap());
    terminal.vt_write(b"\x1b]133;A\x1b\\");
    assert!(terminal.is_cursor_at_prompt().unwrap());
    // The alternate screen never counts as a prompt.
    terminal.vt_write(b"\x1b[?1049h");
    assert!(!terminal.is_cursor_at_prompt().unwrap());
}

#[test]
fn memory_usage_reports_each_screen() {
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");

    // Upstream: the alternate screen's fields "are all zero until a
    // program first switches to it".
    let fresh = terminal.memory_usage().expect("memory usage should read");
    assert_eq!(fresh.alternate.pages, 0);
    assert_eq!(fresh.alternate.virtual_bytes, 0);
    assert_eq!(fresh.alternate.resident_bytes, 0);
    assert_eq!(fresh.alternate.compressed_pages, 0);
    assert_eq!(fresh.alternate.compressed_bytes, 0);
    assert_eq!(fresh.alternate.image_bytes, 0);

    // The primary screen always has its visible rows in at least one page.
    assert!(fresh.primary.pages >= 1);
    assert!(fresh.primary.resident_bytes > 0);
    // Upstream: virtual bytes are "always at least
    // `primary_resident_bytes`".
    assert!(fresh.primary.virtual_bytes >= fresh.primary.resident_bytes);
    // Upstream: compressed bytes are "already included in
    // `primary_resident_bytes`". That holds whether or not this platform
    // supports compression (the compressed fields are zero if it doesn't).
    assert!(fresh.primary.compressed_bytes <= fresh.primary.resident_bytes);

    // Once a program switches to the alternate screen, it gets pages.
    terminal.vt_write(b"\x1b[?1049h");
    let alternate = terminal.memory_usage().expect("memory usage should read");
    assert!(alternate.alternate.pages >= 1);
}

#[test]
fn terminfo_name_answers_xtgettcap() {
    // XTGETTCAP query for "TN" (hex 544e).
    let query = b"\x1bP+q544e\x1b\\";
    // Unset names are not reported at all.
    assert_eq!(pty_output(|_| {}, query), b"");
    assert_eq!(
        pty_output(
            |terminal| {
                terminal.set_terminfo_name("xterm-256color").unwrap();
            },
            query
        ),
        // "xterm-256color" in hex.
        b"\x1bP1+r544E=787465726D2D323536636F6C6F72\x1b\\"
    );
    // Upstream doesn't require UTF-8: the bytes are hex-encoded as-is.
    assert_eq!(
        pty_output(
            |terminal| {
                terminal.set_terminfo_name(b"x\xff").unwrap();
            },
            query
        ),
        b"\x1bP1+r544E=78FF\x1b\\"
    );
    // An empty name clears it again.
    assert_eq!(
        pty_output(
            |terminal| {
                terminal.set_terminfo_name("xterm-256color").unwrap();
                terminal.set_terminfo_name("").unwrap();
            },
            query
        ),
        b""
    );

    let mut terminal = Terminal::new(8, 2).expect("terminal should initialize");
    assert!(matches!(
        terminal.set_terminfo_name("x".repeat(129)),
        Err(Error::InvalidValue)
    ));
}

#[test]
fn cursor_style_preserves_independent_attributes() {
    use crate::{
        color::{PaletteIndex, Rgb},
        style::{Style, StyleColor, Underline},
    };

    let mut terminal = Terminal::new(80, 24).unwrap();
    let default = Style::default();
    assert!(default.is_default());

    // Complementary flag sets catch swapped bits; a curly underline
    // exercises more than one bit of the packed underline field.
    terminal.vt_write(b"\x1b[1;3;7;9;4:3;38;2;17;83;201;48;5;42m");
    let expected = Style {
        bold: true,
        italic: true,
        inverse: true,
        strikethrough: true,
        underline: Underline::Curly,
        fg_color: StyleColor::Rgb(Rgb {
            r: 17,
            g: 83,
            b: 201,
        }),
        bg_color: StyleColor::Palette(PaletteIndex(42)),
        ..default
    };
    assert_eq!(terminal.cursor_style().unwrap(), expected);
    assert!(!expected.is_default());

    terminal.vt_write(b"\x1b[0;2;5;8;53;4:5m");
    assert_eq!(
        terminal.cursor_style().unwrap(),
        Style {
            faint: true,
            blink: true,
            invisible: true,
            overline: true,
            underline: Underline::Dashed,
            ..default
        }
    );
    terminal.vt_write(b"\x1b[0m");
    assert_eq!(terminal.cursor_style().unwrap(), default);
}

#[test]
fn default_cursor_reset_uses_configured_style_and_blink() {
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");
    let mut render_state = RenderState::new().expect("render state should initialize");

    terminal
        .set_default_cursor_style(Some(CursorStyle::Underline))
        .expect("default cursor style should update")
        .set_default_cursor_blink(Some(true))
        .expect("default cursor blink should update");

    terminal.vt_write(b"\x1b[0 q");
    let snapshot = render_state
        .update(&terminal)
        .expect("render state should update");

    assert_eq!(
        snapshot
            .cursor_visual_style()
            .expect("cursor style should be readable"),
        CursorStyle::Underline
    );
    assert!(
        snapshot
            .cursor_blinking()
            .expect("cursor blink should be readable")
    );
}

#[test]
fn glyph_protocol_enabled_setting_updates() {
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");

    terminal
        .set_glyph_protocol_enabled(false)
        .expect("glyph protocol should disable")
        .set_glyph_protocol_enabled(true)
        .expect("glyph protocol should enable");
}
// The next test reaches simdutf, which libghostty-vt DLLs on Windows
// used to crash in, since their C++ global constructors never ran. Pure
// ASCII never reaches it.
#[test]
fn multibyte_utf8_is_decoded() {
    use crate::point::{Coordinate, Point};
    let mut terminal = Terminal::new(8, 3).unwrap();
    // "é" is 0xC3 0xA9. Both bytes must arrive in one write: a character
    // split across writes is finished by the scalar decoder, and never
    // reaches simdutf.
    terminal.vt_write(b"\xc3\xa9");
    let codepoint = terminal
        .grid_ref(Point::Active(Coordinate { x: 0, y: 0 }))
        .unwrap()
        .cell()
        .unwrap()
        .codepoint()
        .unwrap();
    assert_eq!(codepoint, '\u{e9}');
}

#[test]
fn mouse_shape_follows_osc_22() {
    let mut terminal = Terminal::new(8, 3).unwrap();
    assert_eq!(terminal.mouse_shape().unwrap(), mouse::Shape::Text);
    // OSC 22 names the shape with its W3C cursor name.
    terminal.vt_write(b"\x1b]22;pointer\x07");
    assert_eq!(terminal.mouse_shape().unwrap(), mouse::Shape::Pointer);
    terminal.vt_write(b"\x1b]22;nwse-resize\x1b\\");
    assert_eq!(terminal.mouse_shape().unwrap(), mouse::Shape::NwseResize);
    // A name libghostty doesn't know leaves the shape alone.
    terminal.vt_write(b"\x1b]22;not-a-shape\x07");
    assert_eq!(terminal.mouse_shape().unwrap(), mouse::Shape::NwseResize);
    // An empty name gives the pointer back.
    terminal.vt_write(b"\x1b]22;\x1b\\");
    assert_eq!(terminal.mouse_shape().unwrap(), mouse::Shape::Text);
}

fn tiny_terminal() -> Terminal<'static, 'static> {
    Terminal::new(8, 3).expect("terminal should initialize")
}

fn codepoint_at_tracked_ref(terminal: &Terminal<'_, '_>, tracked: &TrackedGridRef) -> char {
    let snapshot = tracked
        .snapshot(terminal)
        .expect("tracked snapshot should not fail")
        .expect("tracked ref should have a value");
    snapshot
        .cell()
        .expect("tracked snapshot should resolve to a cell")
        .codepoint()
        .expect("tracked snapshot cell should expose a codepoint")
}

#[test]
fn tracked_grid_ref_follows_scroll() {
    let mut terminal = tiny_terminal();
    terminal.vt_write(b"alpha\r\nbravo\r\ncharlie");

    let tracked = terminal
        .track_grid_ref(Point::Active(point::Coordinate { x: 0, y: 0 }))
        .expect("tracked grid ref should initialize");

    terminal.vt_write(b"\r\ndelta");

    assert!(tracked.has_value());
    assert_eq!(codepoint_at_tracked_ref(&terminal, &tracked), 'a');
    assert_eq!(
        tracked
            .point(point::Space::Screen)
            .expect("tracked point should resolve")
            .expect("tracked point should have a value")
            .x,
        0
    );
}

#[test]
fn tracked_grid_ref_reports_loss_and_can_set_point() {
    let mut terminal = tiny_terminal();
    terminal.vt_write(b"alpha\r\nbravo\r\ncharlie");

    let mut tracked = terminal
        .track_grid_ref(Point::Active(point::Coordinate { x: 0, y: 0 }))
        .expect("tracked grid ref should initialize");

    terminal.reset();

    assert!(!tracked.has_value());
    assert!(
        tracked
            .snapshot(&terminal)
            .expect("missing tracked snapshot should not fail")
            .is_none()
    );
    assert!(
        tracked
            .point(point::Space::Screen)
            .expect("missing tracked point should not fail")
            .is_none()
    );

    terminal.vt_write(b"echo");
    tracked
        .set(
            &mut terminal,
            Point::Active(point::Coordinate { x: 0, y: 0 }),
        )
        .expect("tracked grid ref should set to a new point");

    assert!(tracked.has_value());
    assert_eq!(codepoint_at_tracked_ref(&terminal, &tracked), 'e');
}

#[test]
fn tracked_grid_ref_survives_terminal_drop() {
    let tracked = {
        let mut terminal = tiny_terminal();
        terminal.vt_write(b"alpha");
        terminal
            .track_grid_ref(Point::Active(point::Coordinate { x: 0, y: 0 }))
            .expect("tracked grid ref should initialize")
    };

    assert!(!tracked.has_value());
    assert!(
        tracked
            .point(point::Space::Screen)
            .expect("detached tracked point should not fail")
            .is_none()
    );
}

#[test]
fn tracked_grid_ref_rejects_different_terminal() {
    let mut first = tiny_terminal();
    first.vt_write(b"alpha");
    let mut second = tiny_terminal();
    second.vt_write(b"bravo");

    let mut tracked = first
        .track_grid_ref(Point::Active(point::Coordinate { x: 0, y: 0 }))
        .expect("tracked grid ref should initialize");

    assert!(matches!(
        tracked.snapshot(&second),
        Err(Error::InvalidValue)
    ));
    assert!(matches!(
        tracked.set(&mut second, Point::Active(point::Coordinate { x: 0, y: 0 })),
        Err(Error::InvalidValue)
    ));
}

#[test]
fn grid_ref_converts_back_to_point() {
    let mut terminal = tiny_terminal();
    terminal.vt_write(b"alpha");

    let original = point::Coordinate { x: 1, y: 0 };
    let grid_ref = terminal
        .grid_ref(Point::Active(original))
        .expect("grid ref should resolve");

    assert_eq!(
        terminal
            .point_from_grid_ref(grid_ref, point::Space::Active)
            .expect("grid ref point conversion should not fail")
            .expect("grid ref should be representable in active space"),
        original
    );
}

/// Bold `A`, then `B`, a space and `C` on the first row.
///
/// Expected checksums, worked out from upstream's `xt_checksum.compute`:
/// bold `A` is 0x41 + 0x80 (bold attribute) = 0xC1, `B` is 0x42 and `C`
/// is 0x43. The DEC calculation omits the space because it isn't the
/// first cell, so the sum is 0x146, negated to 0xFEBA.
const CHECKSUM_SCREEN: &[u8] = b"\x1b[1mA\x1b[0mB C";

/// DECRQCRA with id 7 over row 1, columns 1 through 4.
const DECRQCRA: &[u8] = b"\x1b[7;1;1;1;1;4*y";

/// Write a DECRQCRA and return whatever the terminal replied.
fn request_checksum(terminal: &mut Terminal<'_, '_>, output: &RefCell<Vec<u8>>) -> Vec<u8> {
    output.borrow_mut().clear();
    terminal.vt_write(DECRQCRA);
    output.borrow().clone()
}

#[test]
fn xt_checksum_report_requires_opt_in() {
    let output = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");
    terminal
        .on_pty_write(|_term, bytes| output.borrow_mut().extend_from_slice(bytes))
        .expect("callback should register");
    terminal.vt_write(CHECKSUM_SCREEN);

    // Disabled by default.
    assert_eq!(request_checksum(&mut terminal, &output), b"");

    terminal
        .set_xt_checksum_report_enabled(true)
        .expect("enabling checksum reports should succeed");
    assert_eq!(
        request_checksum(&mut terminal, &output),
        b"\x1bP7!~FEBA\x1b\\"
    );

    terminal
        .set_xt_checksum_report_enabled(false)
        .expect("disabling checksum reports should succeed");
    assert_eq!(request_checksum(&mut terminal, &output), b"");
}

#[test]
fn xt_checksum_xtchecksum_ignored_while_disabled() {
    let output = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");
    terminal
        .on_pty_write(|_term, bytes| output.borrow_mut().extend_from_slice(bytes))
        .expect("callback should register");
    terminal.vt_write(CHECKSUM_SCREEN);

    // XTCHECKSUM 1 (don't negate) while reporting is off is dropped, so
    // the reply after enabling is still the negated DEC checksum.
    terminal.vt_write(b"\x1b[1#y");
    terminal
        .set_xt_checksum_report_enabled(true)
        .expect("enabling checksum reports should succeed");
    assert_eq!(
        request_checksum(&mut terminal, &output),
        b"\x1bP7!~FEBA\x1b\\"
    );

    // Once enabled, the same XTCHECKSUM takes effect: 0x146 unnegated.
    terminal.vt_write(b"\x1b[1#y");
    assert_eq!(
        request_checksum(&mut terminal, &output),
        b"\x1bP7!~0146\x1b\\"
    );
}

#[test]
fn xt_checksum_extension_changes_calculation() {
    let output = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");
    terminal
        .on_pty_write(|_term, bytes| output.borrow_mut().extend_from_slice(bytes))
        .expect("callback should register");
    terminal.vt_write(CHECKSUM_SCREEN);
    terminal
        .set_xt_checksum_report_enabled(true)
        .expect("enabling checksum reports should succeed");

    // Without attributes: 0x41 + 0x42 + 0x43 = 0xC6, negated to 0xFF3A.
    terminal
        .set_xt_checksum_extension(XtChecksumExtension::NO_ATTRIBUTES)
        .expect("valid extension should be accepted");
    assert_eq!(
        request_checksum(&mut terminal, &output),
        b"\x1bP7!~FF3A\x1b\\"
    );

    // Keeping blanks adds the space: 0x146 + 0x20 = 0x166, negated to
    // 0xFE9A.
    terminal
        .set_xt_checksum_extension(XtChecksumExtension::NO_OMIT_BLANKS)
        .expect("valid extension should be accepted");
    assert_eq!(
        request_checksum(&mut terminal, &output),
        b"\x1bP7!~FE9A\x1b\\"
    );

    // The extension also applies after a full reset (RIS), which clears
    // the screen, so rewrite it.
    terminal
        .set_xt_checksum_extension(XtChecksumExtension::NO_NEGATE)
        .expect("valid extension should be accepted");
    terminal.vt_write(b"\x1bc");
    terminal.vt_write(CHECKSUM_SCREEN);
    assert_eq!(
        request_checksum(&mut terminal, &output),
        b"\x1bP7!~0146\x1b\\"
    );

    // The empty set restores the DEC calculation.
    terminal
        .set_xt_checksum_extension(XtChecksumExtension::empty())
        .expect("empty extension should be accepted");
    assert_eq!(
        request_checksum(&mut terminal, &output),
        b"\x1bP7!~FEBA\x1b\\"
    );

    // Bits above 31 are rejected and leave the calculation unchanged.
    let result = terminal.set_xt_checksum_extension(XtChecksumExtension::from_bits_retain(32));
    assert!(matches!(result, Err(Error::InvalidValue)));
    assert_eq!(
        request_checksum(&mut terminal, &output),
        b"\x1bP7!~FEBA\x1b\\"
    );
}

#[test]
fn xt_checksum_extension_unwritten_and_full_codepoints() {
    let output = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");
    terminal
        .on_pty_write(|_term, bytes| output.borrow_mut().extend_from_slice(bytes))
        .expect("callback should register");
    terminal
        .set_xt_checksum_report_enabled(true)
        .expect("enabling checksum reports should succeed");

    // Row 2: column 1 is U+1D400 MATHEMATICAL BOLD CAPITAL A, written
    // without attributes.
    // Row 1: column 1 is never written, column 2 is a bold `X`. Bold is
    // left on so we'd notice it leaking into the unwritten cell.
    terminal.vt_write("\x1b[2;1H\u{1D400}\x1b[1;2H\x1b[1mX".as_bytes());
    let request = |terminal: &mut Terminal<'_, '_>, req: &[u8]| {
        output.borrow_mut().clear();
        terminal.vt_write(req);
        output.borrow().clone()
    };

    // Row 1, columns 1 through 2. Bold `X` is 0x58 + 0x80 = 0xD8.
    // DEC: the unwritten cell is skipped entirely, so `X` is the only
    // cell: 0xD8, negated to 0xFF28.
    let row1 = b"\x1b[7;1;1;1;1;2*y";
    terminal
        .set_xt_checksum_extension(XtChecksumExtension::empty())
        .expect("valid extension should be accepted");
    assert_eq!(request(&mut terminal, row1), b"\x1bP7!~FF28\x1b\\");
    // Unwritten as spaces: the unwritten cell is a space with no style
    // (bold only applies to cells that get printed) and, being the first
    // cell, isn't trimmed: 0x20 + 0xD8 = 0xF8, negated to 0xFF08.
    terminal
        .set_xt_checksum_extension(XtChecksumExtension::UNWRITTEN_AS_SPACES)
        .expect("valid extension should be accepted");
    assert_eq!(request(&mut terminal, row1), b"\x1bP7!~FF08\x1b\\");

    // Row 2, column 1.
    // DEC: anything outside the 8-bit ranges counts as ESC: 0x1B, negated
    // to 0xFFE5.
    let row2 = b"\x1b[7;1;2;1;2;1*y";
    terminal
        .set_xt_checksum_extension(XtChecksumExtension::empty())
        .expect("valid extension should be accepted");
    assert_eq!(request(&mut terminal, row2), b"\x1bP7!~FFE5\x1b\\");
    // Full codepoints: 0x1D400 truncated to 16 bits is 0xD400, negated to
    // 0x2C00.
    terminal
        .set_xt_checksum_extension(XtChecksumExtension::FULL_CODEPOINTS)
        .expect("valid extension should be accepted");
    assert_eq!(request(&mut terminal, row2), b"\x1bP7!~2C00\x1b\\");
}
