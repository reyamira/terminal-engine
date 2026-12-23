//! Terminal state shared by both backends: the small VT in `terminal.rs`, and the
//! native engine session in `session.rs` for the WebGPU module.
use crate::terminal::Terminal;
use libghostty_vt_sys as ffi;
use serde::{Deserialize, Serialize};
use std::hash::{DefaultHasher, Hash, Hasher};

pub type Result<T, E = String> = std::result::Result<T, E>;

/// Words per drawable placement. `example/packed.js` documents the order.
pub const PLACEMENT_WORDS: usize = 16;

#[derive(Clone, Copy, Deserialize)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
    pub cell_width: u32,
    pub cell_height: u32,
}

impl Size {
    pub fn validate_grid(self) -> Result<(), String> {
        if self.columns == 0
            || self.rows == 0
            || self.columns > 512
            || self.rows > 256
            || self.cell_width > 256
            || self.cell_height > 256
        {
            return Err("terminal dimensions exceed browser limits".into());
        }
        Ok(())
    }
}

/// Everything a browser session opts into. The default keeps no history or images.
#[derive(Clone, Copy, Default)]
pub struct Limits {
    pub scrollback_lines: usize,
    pub scrollback_bytes: usize,
    pub image_bytes: u64,
}

/// The revision at which each part of the viewport last changed. Readers keep
/// their own position, so several can follow one terminal and miss updates safely.
#[derive(Default)]
pub struct Revisions {
    pub current: u64,
    pub full: u64,
    pub rows: Vec<u64>,
    /// Contents of rows a packed reader has seen. Ghostty reports the rows a
    /// cursor enters and leaves as dirty, so a dirty row may hold the same cells.
    pub hashes: Vec<Option<u64>>,
    pub images: u64,
    pub state: u64,
}

#[derive(Clone, Default, PartialEq)]
pub struct ViewState {
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub cursor: [u16; 2],
    pub cursor_visible: bool,
    pub cursor_blinking: bool,
    pub cursor_wide_tail: bool,
    pub cursor_style: ffi::CursorStyle::Type,
    pub cursor_color: Option<[u8; 3]>,
    pub scroll_total: u32,
    pub scroll_offset: u32,
    /// Bit positions are documented beside the decoder in `example/packed.js`.
    pub modes: u32,
}

#[derive(Hash)]
pub struct NativeCell<'a> {
    pub text: &'a str,
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub explicit_background: bool,
    pub underline_color: Option<[u8; 3]>,
    pub flags: u16,
    pub width: u8,
    pub selected: bool,
}

#[derive(Serialize)]
pub struct Cell {
    pub text: String,
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub explicit_background: bool,
    pub flags: u16,
    pub width: u8,
}

#[derive(Serialize)]
pub struct Frame {
    pub columns: u16,
    pub rows: u16,
    pub cells: Vec<Vec<Cell>>,
    pub default_background: [u8; 3],
    pub cursor: Option<[u16; 2]>,
    pub position_ms: f64,
    pub exit_code: Option<i32>,
}

/// Hashes consecutive cells of each visited row.
#[derive(Default)]
pub struct RowHashes {
    finished: Vec<(u32, u64)>,
    current: Option<(u32, DefaultHasher)>,
}

impl RowHashes {
    pub fn add(&mut self, y: u32, cell: &NativeCell<'_>) {
        if self.current.as_ref().is_none_or(|(row, _)| *row != y) {
            self.close();
            self.current = Some((y, DefaultHasher::new()));
        }
        if let Some((_, hasher)) = &mut self.current {
            cell.hash(hasher);
        }
    }

    fn close(&mut self) {
        if let Some((row, hasher)) = self.current.take() {
            self.finished.push((row, hasher.finish()));
        }
    }

    pub fn finish(mut self) -> Vec<(u32, u64)> {
        self.close();
        self.finished
    }
}

pub enum SelectionUnit {
    Cells,
    Rectangle,
    Word,
    Line,
}

pub enum Scroll {
    Rows(i32),
    To(u32),
    Bottom,
}

/// A key event. Modifier bits are Shift 1, Control 2, Alt 4 and Super 8.
pub struct KeyEvent<'a> {
    pub action: &'a str,
    pub key: ffi::Key::Type,
    pub modifiers: ffi::Mods,
    pub consumed_modifiers: ffi::Mods,
    pub unshifted_codepoint: Option<char>,
    pub text: &'a str,
}

pub struct MouseEvent<'a> {
    pub action: &'a str,
    pub button: &'a str,
    pub column: u32,
    pub row: u32,
    /// Position within the cell, from zero to below one.
    pub fraction: [f64; 2],
    pub modifiers: ffi::Mods,
}

pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    pub generation: u64,
    /// Bytes per pixel: gray, gray and alpha, RGB, or RGBA.
    pub channels: u8,
    pub pixels: &'a [u8],
}

impl Terminal {
    pub fn frame(&mut self, position_ms: f64, exit_code: Option<i32>) -> Result<Frame> {
        self.refresh()?;
        let columns = usize::from(self.size.columns);
        let mut cells: Vec<Vec<Cell>> = Vec::with_capacity(usize::from(self.size.rows));
        self.visit_rows(
            |_, _| true,
            |y, cell| {
                if cells.len() == y as usize {
                    cells.push(Vec::with_capacity(columns));
                }
                cells[y as usize].push(Cell {
                    text: cell.text.to_owned(),
                    foreground: cell.foreground,
                    background: cell.background,
                    explicit_background: cell.explicit_background,
                    flags: cell.flags,
                    width: cell.width,
                });
                Ok(())
            },
        )?;
        Ok(Frame {
            columns: self.size.columns,
            rows: self.size.rows,
            cells,
            default_background: self.view.background,
            cursor: self.view.cursor_visible.then_some(self.view.cursor),
            position_ms,
            exit_code,
        })
    }
}
