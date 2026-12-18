use super::{COLUMNS, ROWS, Result};
use terminal_engine::headless::{Appearance, CellColor};
use terminal_engine::{
    CursorDefaultStyle, CursorDefaults, SelectionInput, Session, SessionOptions, Theme,
};

pub const CASES: [&str; 16] = [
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
    "combined",
];
pub const STAGES: [&str; 5] = ["control", "enabled", "updated", "held", "released"];

// Cell rectangles use zero-based coordinates and exclusive right/bottom edges.
pub const REGIONS: [(&str, [u32; 4]); 14] = [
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
    ("unicode", [2, 1, 30, 2]),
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
    if matches!(case, "contrast" | "combined") {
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
        session.feed("\x1b[?2027h\x1b[2;3He\u{301}日本👩\u{200d}💻\x1b[13;3H".as_bytes())?;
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
        "unicode" => &["unicode"],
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
