use super::{COLUMNS, ROWS, Result};
use terminal_engine::headless::{Appearance, CellColor};
use terminal_engine::{
    CursorDefaultStyle, CursorDefaults, SelectionInput, Session, SessionOptions, Theme,
};

pub const CASES: [&str; 20] = [
    "faint",
    "contrast",
    "transparency",
    "cell_transparency",
    "selection",
    "search",
    "cursor_block",
    "cursor_block_opaque",
    "cursor_bar",
    "cursor_underline",
    "cursor_hollow",
    "ime",
    "ime_edge",
    "ime_overflow",
    "unicode",
    "scripts",
    "typography",
    "decorations",
    "decoration_contrast",
    "combined",
];
pub const STAGES: [&str; 5] = ["control", "enabled", "updated", "held", "released"];

// Cell rectangles use zero-based coordinates and exclusive right/bottom edges.
pub const REGIONS: [(&str, [u32; 4]); 37] = [
    ("faint", [2, 2, 30, 3]),
    ("contrast", [2, 4, 30, 5]),
    ("transparency", [32, 1, 39, 3]),
    ("cell_transparency", [2, 6, 30, 7]),
    ("selection", [2, 8, 14, 9]),
    ("search_other", [2, 10, 7, 11]),
    ("search_active", [18, 10, 23, 11]),
    // Native bar sprites can extend one pixel left of the cursor's cell.
    ("cursor", [1, 12, 3, 13]),
    ("ime", [2, 12, 16, 13]),
    ("ime_edge", [30, 12, 40, 13]),
    ("ime_overflow", [0, 12, 40, 13]),
    ("combining", [2, 1, 3, 2]),
    ("wide", [3, 1, 7, 2]),
    ("emoji_zwj", [7, 1, 9, 2]),
    ("emoji_modifier", [10, 1, 12, 2]),
    ("text_selector", [13, 1, 14, 2]),
    ("emoji_selector", [15, 1, 17, 2]),
    ("flag", [18, 1, 20, 2]),
    ("keycap", [21, 1, 23, 2]),
    ("multiple_marks", [24, 1, 25, 2]),
    ("arabic", [2, 3, 8, 4]),
    ("devanagari", [10, 3, 18, 4]),
    ("thai", [21, 3, 30, 4]),
    ("normal", [2, 5, 7, 6]),
    ("bold", [8, 5, 13, 6]),
    ("italic", [14, 5, 19, 6]),
    ("bold_italic", [20, 5, 25, 6]),
    ("ligatures", [26, 5, 38, 6]),
    ("underline_single", [2, 7, 6, 8]),
    ("underline_double_faint", [7, 7, 11, 8]),
    ("underline_curly_color", [12, 7, 16, 8]),
    ("underline_dotted", [17, 7, 21, 8]),
    ("underline_dashed", [22, 7, 26, 8]),
    ("strikethrough", [27, 7, 31, 8]),
    ("overline", [32, 7, 36, 8]),
    ("marker", [0, 0, 1, 1]),
    ("update", [2, 14, 30, 15]),
];

pub fn session(cell: (u32, u32)) -> Result<Session> {
    let mut session = Session::replay({
        let mut options: SessionOptions = Default::default();
        options.columns = COLUMNS;
        options.rows = ROWS;
        options.cell_width = cell.0;
        options.cell_height = cell.1;
        options.shell_integration = false;
        options
    })?;
    session.set_theme(&Theme {
        foreground: Some(0xd5deef),
        background: Some(0x101827),
        cursor: Some(0x7dd3fc),
        ..Default::default()
    })?;
    session.feed(b"\x1b[?25l\x1b[2J\x1b[3;3H\x1b[4mFAINT underline 0123456789\x1b[0m\x1b[5;3H\x1b[38;2;25;32;46mlow contrast text 012345\x1b[0m\x1b[7;3H\x1b[48;2;45;80;120m explicit background        \x1b[0m\x1b[9;3Hselected text and plain text\x1b[11;3Hmatch   plain   match\x1b[15;3Hupdate 0000\x1b[13;3H")?;
    marker(&mut session, 0)?;
    Ok(session)
}

pub fn appearance(case: &str) -> Appearance {
    let mut result = Appearance::default();
    if matches!(case, "transparency" | "cell_transparency" | "combined") {
        result.background_opacity = 0.55;
        result.background_opacity_cells = case != "transparency";
    }
    if matches!(case, "contrast" | "decoration_contrast" | "combined") {
        result.minimum_contrast = 7.0;
    }
    if case.starts_with("cursor_") || case == "combined" {
        result.cursor_opacity = 0.65;
    }
    if case == "cursor_block_opaque" {
        result.cursor_opacity = 1.0;
    }
    result.selection_foreground = Some(CellColor::Rgb(255, 240, 210));
    result.selection_background = Some(CellColor::Rgb(91, 42, 121));
    result.search_foreground = Some(CellColor::Rgb(10, 20, 30));
    result.search_background = Some(CellColor::Rgb(100, 220, 160));
    result.search_selected_foreground = Some(CellColor::Rgb(20, 10, 5));
    result.search_selected_background = Some(CellColor::Rgb(255, 155, 70));
    result
}

pub fn enable(session: &mut Session, case: &str) -> Result<()> {
    if matches!(case, "faint" | "combined") {
        session.feed(b"\x1b[3;3H\x1b[2;4mFAINT underline 0123456789\x1b[0m\x1b[13;3H")?;
    }
    if matches!(case, "selection" | "combined") {
        let selected = session.select(SelectionInput {
            kind: "range".into(),
            column: 2,
            row: 8,
            end_column: Some(13),
            end_row: Some(8),
            rectangle: false,
        })?;
        if selected != "selected tex" {
            return Err(format!("selection fixture selected {selected:?}").into());
        }
    }
    if matches!(case, "search" | "combined") {
        let result = session.search("match", None)?;
        if result.total_matches != 2 || result.selected.is_none() {
            return Err("search fixture needs two matches and an active match".into());
        }
    }
    if case.starts_with("cursor_") || case.starts_with("ime") || case == "combined" {
        let style = match case {
            "cursor_bar" => CursorDefaultStyle::Bar,
            "cursor_underline" => CursorDefaultStyle::Underline,
            "cursor_hollow" => CursorDefaultStyle::Hollow,
            _ => CursorDefaultStyle::Block,
        };
        session.set_cursor_defaults(CursorDefaults {
            style: Some(style),
            blink: Some(false),
        })?;
        session.feed(b"\x1b[13;3H\x1b[0 q\x1b[?25h")?;
    }
    if matches!(case, "ime" | "combined") {
        session.set_preedit("ni\u{301} 日本")?;
    }
    if case == "ime_edge" {
        session.feed(b"\x1b[13;40H")?;
        session.set_preedit("e\u{301}日本")?;
    }
    if case == "ime_overflow" {
        session.feed(b"\x1b[13;40H")?;
        session.set_preedit(&format!("{}e\u{301}日本", "long ".repeat(10)))?;
    }
    if case == "unicode" {
        session.feed("\x1b[?2027h\x1b[2;3He\u{301}日本👩\u{200d}💻 👍🏽 ☀\u{fe0e} ☀\u{fe0f} 🇯🇵 1\u{fe0f}\u{20e3} a\u{323}\u{302}\x1b[13;3H".as_bytes())?;
        let frame = session.frame()?;
        let row = frame.lines.iter().find(|row| row.viewport_y == 1).unwrap();
        for (column, text, width) in [
            (2, "e\u{301}", 1),
            (3, "日", 2),
            (4, "", 0),
            (5, "本", 2),
            (6, "", 0),
            (7, "👩\u{200d}💻", 2),
            (8, "", 0),
            (10, "👍🏽", 2),
            (11, "", 0),
            (13, "☀\u{fe0e}", 1),
            (15, "☀\u{fe0f}", 2),
            (16, "", 0),
            (18, "🇯🇵", 2),
            (19, "", 0),
            (21, "1\u{fe0f}\u{20e3}", 2),
            (22, "", 0),
            (24, "a\u{323}\u{302}", 1),
        ] {
            let cell = &row.cells[column];
            if cell.text != text || cell.width != width {
                return Err(format!(
                    "Unicode cell {column}: {:?}/{} != {text:?}/{width}",
                    cell.text, cell.width
                )
                .into());
            }
        }
    }
    if case == "scripts" {
        session.feed(
            "\x1b[?2027h\x1b[4;3Hسلام\x1b[4;11Hक्षि नमस्ते\x1b[4;22Hภาษาไทย\x1b[13;3H".as_bytes(),
        )?;
    }
    if case == "typography" {
        session.feed(b"\x1b[6;3HAg09!\x1b[6;9H\x1b[1mAg09!\x1b[0m\x1b[6;15H\x1b[3mAg09!\x1b[0m\x1b[6;21H\x1b[1;3mAg09!\x1b[0m\x1b[6;27H!= -> === ffi\x1b[13;3H")?;
    }
    if matches!(case, "decorations" | "decoration_contrast") {
        let colors = if case == "decoration_contrast" {
            "\x1b[38;2;25;32;46;58;2;25;32;46m"
        } else {
            ""
        };
        // Spaces isolate decoration geometry from glyph antialiasing.
        for (column, style) in [
            (3, "4"),
            (8, "2;4:2"),
            (
                13,
                if case == "decorations" {
                    "4:3;58;2;240;90;120"
                } else {
                    "4:3"
                },
            ),
            (18, "4:4"),
            (23, "4:5"),
            (28, "9"),
            (33, "53"),
        ] {
            session.feed(
                format!("\x1b[8;{column}H\x1b[0m{colors}\x1b[{style}m    \x1b[0m").as_bytes(),
            )?;
        }
        session.feed(b"\x1b[13;3H")?;
    }
    Ok(())
}

pub fn exercised_regions(case: &str) -> &'static [&'static str] {
    match case {
        "combined" => &[
            "faint",
            "contrast",
            "transparency",
            "cell_transparency",
            "selection",
            "search_other",
            "search_active",
            "ime",
        ],
        case if case.starts_with("cursor_") => &["cursor"],
        "faint" => &["faint"],
        "contrast" => &["contrast"],
        "transparency" => &["transparency"],
        "cell_transparency" => &["cell_transparency"],
        "selection" => &["selection"],
        "search" => &["search_other", "search_active"],
        "ime" => &["ime"],
        "ime_edge" => &["ime_edge"],
        "ime_overflow" => &["ime_overflow"],
        "unicode" => &[
            "combining",
            "wide",
            "emoji_zwj",
            "emoji_modifier",
            "text_selector",
            "emoji_selector",
            "flag",
            "keycap",
            "multiple_marks",
        ],
        "scripts" => &["arabic", "devanagari", "thai"],
        "typography" => &["normal", "bold", "italic", "bold_italic", "ligatures"],
        "decorations" | "decoration_contrast" => &[
            "underline_single",
            "underline_double_faint",
            "underline_curly_color",
            "underline_dotted",
            "underline_dashed",
            "strikethrough",
            "overline",
        ],
        _ => unreachable!(),
    }
}

pub fn marker(session: &mut Session, index: u8) -> Result<()> {
    // Inverse cells remain opaque even with background-opacity-cells enabled.
    session.feed(
        format!(
            "\x1b7\x1b[1;1H\x1b[0;38;2;{};91;219;7m \x1b[0m\x1b8",
            40 + index * 40
        )
        .as_bytes(),
    )?;
    Ok(())
}

pub fn update(session: &mut Session, index: u8) -> Result<()> {
    session.feed(format!("\x1b7\x1b[15;3Hupdate {index:04}\x1b8").as_bytes())?;
    marker(session, index)
}
