//! Packed incremental frames. Buffers are reused; JavaScript reads them in place.
//! `example/packed.js` is the only decoder of this layout. Change both together.
use crate::{
    state::{Result, RowHashes},
    terminal::Terminal,
};
use libghostty_vt_sys as ffi;

pub const VERSION: u32 = 1;
/// The cell's first word is an index into `clusters` rather than one code point.
const CLUSTER: u32 = 1 << 31;
const EXPLICIT_BACKGROUND: u32 = 1 << 26;
const UNDERLINE_COLOR: u32 = 1 << 27;
const SELECTED: u32 = 1 << 28;
/// Kitty's placeholder draws an image, never a glyph.
const PLACEHOLDER: char = '\u{10EEEE}';

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Change {
    None = 0,
    /// Only the cursor, modes or scroll position changed.
    State = 1,
    /// Some rows or the image list changed.
    Partial = 2,
    /// Every row is present. The caller must discard its previous grid.
    Full = 3,
}

#[derive(Default)]
pub struct Packed {
    pub header: Vec<u32>,
    pub rows: Vec<u32>,
    /// Four words per cell, `columns` cells for each entry in `rows`.
    pub cells: Vec<u32>,
    /// A length followed by that many code points, for each indexed cluster.
    pub clusters: Vec<u32>,
    pub placements: Vec<u32>,
}

fn color([r, g, b]: [u8; 3]) -> u32 {
    u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

impl Packed {
    /// Describe everything that changed after `since`. An unknown, missed or
    /// pre-resize revision produces a complete frame.
    pub fn update(&mut self, terminal: &mut Terminal, since: u64) -> Result<Change> {
        terminal.refresh()?;
        let current = terminal.revisions.current;
        let full = since < terminal.revisions.full || since > current;
        let since = if full { 0 } else { since };
        self.rows.clear();
        self.cells.clear();
        self.clusters.clear();
        let images_changed = full || terminal.revisions.images > since;
        if images_changed {
            terminal.placements(&mut self.placements)?;
        }
        if full || terminal.revisions.rows.iter().any(|row| *row > since) {
            let Self {
                rows,
                cells,
                clusters,
                ..
            } = self;
            let mut hashes = RowHashes::default();
            terminal.visit_rows(
                |y, revision| {
                    let include = full || revision > since;
                    if include {
                        rows.push(y);
                    }
                    include
                },
                |y, cell| {
                    hashes.add(y, &cell);
                    let mut characters = cell.text.chars();
                    let first = match (characters.next(), characters.next()) {
                        (None, _) | (Some(PLACEHOLDER), _) => 0,
                        (Some(only), None) => only as u32,
                        (Some(_), Some(_)) => {
                            let index = clusters.len();
                            clusters.push(0);
                            clusters.extend(cell.text.chars().map(|c| c as u32));
                            clusters[index] = (clusters.len() - index - 1) as u32;
                            CLUSTER | index as u32
                        }
                    };
                    let mut foreground = color(cell.foreground) | u32::from(cell.width) << 24;
                    if cell.explicit_background {
                        foreground |= EXPLICIT_BACKGROUND;
                    }
                    if cell.underline_color.is_some() {
                        foreground |= UNDERLINE_COLOR;
                    }
                    if cell.selected {
                        foreground |= SELECTED;
                    }
                    let flags = u32::from(cell.flags);
                    cells.extend([
                        first,
                        foreground,
                        color(cell.background) | (flags & 0xff) << 24,
                        cell.underline_color.map_or(0, color) | (flags >> 8 & 7) << 24,
                    ]);
                    Ok(())
                },
            )?;
            for (y, hash) in hashes.finish() {
                terminal.revisions.hashes[y as usize] = Some(hash);
            }
        }
        let change = if full {
            Change::Full
        } else if !self.rows.is_empty() || images_changed {
            Change::Partial
        } else if terminal.revisions.state > since {
            Change::State
        } else {
            Change::None
        };
        let state = &terminal.view;
        self.header.clear();
        self.header.extend([
            VERSION,
            change as u32,
            current as u32,
            (current >> 32) as u32,
            u32::from(terminal.size.columns),
            u32::from(terminal.size.rows),
            terminal.size.cell_width,
            terminal.size.cell_height,
            self.rows.len() as u32,
            u32::from(images_changed),
            u32::from(state.cursor[0]),
            u32::from(state.cursor[1]),
            u32::from(state.cursor_visible)
                | u32::from(state.cursor_blinking) << 1
                | u32::from(state.cursor_wide_tail) << 2
                | u32::from(state.cursor_color.is_some()) << 3
                | match state.cursor_style {
                    ffi::CursorStyle::BAR => 1,
                    ffi::CursorStyle::UNDERLINE => 2,
                    ffi::CursorStyle::BLOCK_HOLLOW => 3,
                    _ => 0,
                } << 4,
            state.cursor_color.map_or(0, color),
            color(state.foreground),
            color(state.background),
            state.scroll_total,
            state.scroll_offset,
            state.modes,
        ]);
        Ok(change)
    }
}
