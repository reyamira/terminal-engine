use crate::graphics::{self, GraphicPlacement};
use anyhow::{Result, bail};
use serde::Serialize;
use std::fmt::Write;
use terminal_engine::{FrameCell, InputModes, Session, View};

const MAX_ANSI_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Frame {
    pub columns: u16,
    pub rows: u16,
    pub ansi: String,
    pub images: Vec<GraphicPlacement>,
    // Byte boundaries into ANSI; skipped on the legacy full-frame wire format.
    #[serde(skip)]
    pub(crate) viewport_ends: Vec<usize>,
    #[serde(rename = "input_modes", skip_serializing_if = "Option::is_none")]
    pub input_modes: Option<InputModes>,
    pub mouse_tracking: &'static str,
    pub bracketed_paste: bool,
    pub mouse_sgr: bool,
    pub scrollback_allowed: bool,
}

pub(super) fn capture_view(
    session: &Session,
    view: &mut View,
    limits: &crate::Limits,
) -> Result<Frame> {
    let modes = session.input_modes()?;
    let native = view.frame()?;
    let mut result = visible_ansi(native, modes, limits)?;
    result.images = graphics::capture_placements(session, &native.placements, limits)?;
    Ok(result)
}

fn visible_ansi(
    native: &terminal_engine::Frame,
    modes: InputModes,
    limits: &crate::Limits,
) -> Result<Frame> {
    let columns = u16::try_from(native.columns)?;
    let rows = u16::try_from(native.rows)?;
    limits.validate_viewport(columns, rows)?;
    let mut ansi = String::with_capacity(usize::from(columns) * usize::from(rows) * 4);
    let max_ansi_bytes = MAX_ANSI_BYTES.min(limits.max_frame_bytes);
    let mut viewport_ends = Vec::with_capacity(usize::from(rows) + 2);
    // Disable wrapping while painting absolute rows. No terminal strings, hyperlinks,
    // titles, or child-controlled control bytes leave the host in a viewport frame.
    write!(
        ansi,
        "\x1b]10;rgb:{:02x}/{:02x}/{:02x}\x1b\\\x1b]11;rgb:{:02x}/{:02x}/{:02x}\x1b\\\x1b[?25l\x1b[?7l\x1b[0m\x1b[H\x1b[2J",
        (native.foreground >> 16) & 255,
        (native.foreground >> 8) & 255,
        native.foreground & 255,
        (native.background >> 16) & 255,
        (native.background >> 8) & 255,
        native.background & 255
    )?;
    viewport_ends.push(ansi.len());
    let mut previous: Option<&FrameCell> = None;
    for row in &native.lines {
        let Some(index) = row.index else {
            continue;
        };
        if index >= native.rows {
            continue;
        }
        write!(ansi, "\x1b[{};1H", index + 1)?;
        for cell in &row.cells {
            if cell.width == 0 {
                continue;
            }
            if previous.is_none_or(|last| !same_style(last, cell)) {
                write_style(&mut ansi, cell)?;
                previous = Some(cell);
            }
            if cell.text.is_empty() || cell.image_placeholder {
                ansi.push(' ');
            } else {
                for character in cell.text.chars() {
                    if !character.is_control() {
                        ansi.push(character);
                    }
                    if ansi.len() > max_ansi_bytes {
                        bail!("visible ANSI frame exceeds configured byte limit");
                    }
                }
            }
            if ansi.len() > max_ansi_bytes {
                bail!("visible ANSI frame exceeds configured byte limit");
            }
        }
        viewport_ends.push(ansi.len());
    }
    let cursor = &native.cursor;
    let shape = match cursor.style {
        "bar" => 6,
        "underline" => 4,
        _ => 2,
    };
    let shape = if cursor.blink { shape - 1 } else { shape };
    write!(
        ansi,
        "\x1b[0m\x1b[?7h\x1b[{} q\x1b[{};{}H",
        shape,
        cursor.row.min(native.rows.saturating_sub(1)) + 1,
        cursor.column.min(native.columns.saturating_sub(1)) + 1
    )?;
    if cursor.visible {
        ansi.push_str("\x1b[?25h");
    }
    if ansi.len() > max_ansi_bytes {
        bail!("visible ANSI frame exceeds configured byte limit");
    }
    viewport_ends.push(ansi.len());
    let mouse_tracking = if modes.any_mouse {
        "any"
    } else if modes.button_mouse {
        "button"
    } else if modes.normal_mouse {
        "normal"
    } else if modes.x10_mouse {
        "x10"
    } else {
        "none"
    };
    Ok(Frame {
        columns,
        rows,
        ansi,
        images: Vec::new(),
        viewport_ends,
        input_modes: Some(modes),
        mouse_tracking,
        bracketed_paste: modes.bracketed_paste,
        mouse_sgr: modes.sgr_mouse || modes.sgr_pixels_mouse,
        scrollback_allowed: true,
    })
}

fn same_style(a: &FrameCell, b: &FrameCell) -> bool {
    a.fg == b.fg
        && a.bg == b.bg
        && a.bold == b.bold
        && a.italic == b.italic
        && a.underline == b.underline
        && a.underline_color == b.underline_color
        && a.strikethrough == b.strikethrough
        && a.overline == b.overline
        && a.blink == b.blink
        && a.background_explicit == b.background_explicit
        && a.inverse == b.inverse
        && a.faint == b.faint
        && a.invisible == b.invisible
        && a.pre_faint_foreground == b.pre_faint_foreground
}
fn write_style(ansi: &mut String, cell: &FrameCell) -> std::fmt::Result {
    // Recover pre-display colors, then preserve native SGR effects and default
    // backgrounds. Kitty below-background images need SGR 49, not equivalent RGB.
    let display_foreground = cell.pre_faint_foreground.unwrap_or(cell.fg);
    let (foreground, background) = if cell.inverse {
        (cell.bg, display_foreground)
    } else {
        (display_foreground, cell.bg)
    };
    write!(
        ansi,
        "\x1b[0;38;2;{};{};{}m",
        (foreground >> 16) & 255,
        (foreground >> 8) & 255,
        foreground & 255
    )?;
    if cell.background_explicit {
        write!(
            ansi,
            "\x1b[48;2;{};{};{}m",
            (background >> 16) & 255,
            (background >> 8) & 255,
            background & 255
        )?;
    } else {
        ansi.push_str("\x1b[49m");
    }
    for (enabled, code) in [
        (cell.bold, 1),
        (cell.faint, 2),
        (cell.italic, 3),
        (cell.blink, 5),
        (cell.inverse, 7),
        (cell.invisible, 8),
        (cell.strikethrough, 9),
        (cell.overline, 53),
    ] {
        if enabled {
            write!(ansi, "\x1b[{code}m")?;
        }
    }
    let underline = match cell.underline {
        "single" => 1,
        "double" => 2,
        "curly" => 3,
        "dotted" => 4,
        "dashed" => 5,
        _ => 0,
    };
    if underline != 0 {
        write!(ansi, "\x1b[4:{underline}m")?;
    }
    if let Some(color) = cell.underline_color {
        write!(
            ansi,
            "\x1b[58;2;{};{};{}m",
            (color >> 16) & 255,
            (color >> 8) & 255,
            color & 255
        )?;
    }
    Ok(())
}
