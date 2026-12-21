//! Owns the native VT handles. No callbacks, PTY, filesystem or browser grants.
use crate::recording::Size;
use libghostty_vt_sys as ffi;
use serde::Serialize;
use std::{
    ffi::c_void,
    hash::{DefaultHasher, Hash, Hasher},
    ptr,
};

pub type Result<T, E = String> = std::result::Result<T, E>;

pub struct Terminal {
    pub(crate) terminal: ffi::Terminal,
    pub(crate) state: ffi::RenderState,
    rows: ffi::RenderStateRowIterator,
    cells: ffi::RenderStateRowCells,
    pub(crate) images: ffi::RenderStateImageIterator,
    text: Vec<u8>,
    placements: u64,
    pub size: Size,
    pub revisions: Revisions,
    pub view: ViewState,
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

pub(crate) fn check(code: ffi::Result::Type) -> Result<()> {
    if code == ffi::Result::SUCCESS {
        Ok(())
    } else {
        Err(format!("Ghostty VT error {code}"))
    }
}

pub(crate) fn out<T>(value: &mut T) -> *mut c_void {
    ptr::from_mut(value).cast()
}
pub(crate) fn input<T>(value: &T) -> *const c_void {
    ptr::from_ref(value).cast()
}
fn rgb(color: ffi::ColorRgb) -> [u8; 3] {
    [color.r, color.g, color.b]
}

impl Terminal {
    pub fn new(size: Size) -> Result<Self> {
        Self::with_limits(size, Limits::default())
    }

    pub fn with_limits(size: Size, limits: Limits) -> Result<Self> {
        size.validate_grid()?;
        let mut this = Self {
            terminal: ptr::null_mut(),
            state: ptr::null_mut(),
            rows: ptr::null_mut(),
            cells: ptr::null_mut(),
            images: ptr::null_mut(),
            text: Vec::with_capacity(64),
            placements: 0,
            size,
            revisions: Revisions::default(),
            view: ViewState::default(),
        };
        // Each constructor stores only its owned handle. Drop handles partial failure.
        unsafe {
            check(ffi::ghostty_terminal_new(
                ptr::null(),
                &mut this.terminal,
                size.columns,
                size.rows,
            ))?;
            check(ffi::ghostty_terminal_set(
                this.terminal,
                ffi::TerminalOption::SCROLLBACK_MAX_BYTES,
                input(&limits.scrollback_bytes),
            ))?;
            check(ffi::ghostty_terminal_set(
                this.terminal,
                ffi::TerminalOption::SCROLLBACK_MAX_LINES,
                input(&limits.scrollback_lines),
            ))?;
            check(ffi::ghostty_terminal_set(
                this.terminal,
                ffi::TerminalOption::APC_MAX_BYTES,
                input(&4096usize),
            ))?;
            check(ffi::ghostty_terminal_set(
                this.terminal,
                ffi::TerminalOption::CLIPBOARD_WRITE_MAX_BYTES,
                input(&0usize),
            ))?;
            this.configure_images(limits.image_bytes)?;
            check(ffi::ghostty_render_state_new(ptr::null(), &mut this.state))?;
            check(ffi::ghostty_render_state_row_iterator_new(
                ptr::null(),
                &mut this.rows,
            ))?;
            check(ffi::ghostty_render_state_row_cells_new(
                ptr::null(),
                &mut this.cells,
            ))?;
            check(ffi::ghostty_render_state_image_iterator_new(
                ptr::null(),
                &mut this.images,
            ))?;
        }
        this.resize(size)?;
        Ok(this)
    }

    pub fn write(&mut self, bytes: &[u8]) {
        // Handles stay live, bytes remain valid for the synchronous parser call.
        unsafe { ffi::ghostty_terminal_vt_write(self.terminal, bytes.as_ptr(), bytes.len()) }
    }

    pub fn resize(&mut self, size: Size) -> Result<()> {
        size.validate_grid()?;
        unsafe {
            check(ffi::ghostty_terminal_resize(
                self.terminal,
                size.columns,
                size.rows,
                size.cell_width,
                size.cell_height,
            ))?;
        }
        self.size = size;
        Ok(())
    }

    pub(crate) fn get<T>(&self, key: ffi::TerminalData::Type, value: &mut T) -> Result<()> {
        unsafe { check(ffi::ghostty_terminal_get(self.terminal, key, out(value))) }
    }

    pub(crate) fn set(
        &mut self,
        key: ffi::TerminalOption::Type,
        value: *const c_void,
    ) -> Result<()> {
        unsafe { check(ffi::ghostty_terminal_set(self.terminal, key, value)) }
    }

    fn mode(&self, mode: u16) -> Result<bool> {
        let mut config = ffi::TerminalModeConfig { mode, value: false };
        self.get(ffi::TerminalData::MODE, &mut config)?;
        Ok(config.value)
    }

    fn colors(&self) -> Result<ffi::RenderStateColors> {
        let mut colors = ffi::sized!(ffi::RenderStateColors);
        unsafe {
            check(ffi::ghostty_render_state_get(
                self.state,
                ffi::RenderStateData::COLORS,
                out(&mut colors),
            ))?;
        }
        Ok(colors)
    }

    fn read_view(&self) -> Result<ViewState> {
        let colors = self.colors()?;
        let mut cursor = ffi::sized!(ffi::RenderStateCursor);
        unsafe {
            check(ffi::ghostty_render_state_get(
                self.state,
                ffi::RenderStateData::CURSOR,
                out(&mut cursor),
            ))?;
        }
        let mut screen = ffi::TerminalScreen::PRIMARY;
        self.get(ffi::TerminalData::ACTIVE_SCREEN, &mut screen)?;
        let mut scrollbar = ffi::TerminalScrollbar::default();
        self.get(ffi::TerminalData::SCROLLBAR, &mut scrollbar)?;
        let mouse = if self.mode(1003)? {
            4
        } else if self.mode(1002)? {
            3
        } else if self.mode(1000)? {
            2
        } else {
            u32::from(self.mode(9)?)
        };
        let modes = u32::from(screen == ffi::TerminalScreen::ALTERNATE)
            | u32::from(self.mode(2004)?) << 1
            | u32::from(self.mode(1)?) << 2
            | u32::from(self.mode(1007)?) << 3
            | mouse << 4
            | u32::from(self.mode(1006)?) << 7;
        Ok(ViewState {
            foreground: rgb(colors.foreground),
            background: rgb(colors.background),
            // Coordinates have no meaning while the cursor is outside the viewport.
            cursor: if cursor.viewport_has_value {
                [cursor.viewport_x, cursor.viewport_y]
            } else {
                [0, 0]
            },
            cursor_visible: cursor.visible && cursor.viewport_has_value,
            cursor_blinking: cursor.blinking,
            cursor_wide_tail: cursor.viewport_has_value && cursor.wide_tail,
            cursor_style: cursor.visual_style,
            cursor_color: colors.cursor_has_value.then(|| rgb(colors.cursor)),
            scroll_total: u32::try_from(scrollbar.total).map_err(|e| e.to_string())?,
            scroll_offset: u32::try_from(scrollbar.offset).map_err(|e| e.to_string())?,
            modes,
        })
    }

    /// Capture the viewport once and record what moved. Every reader shares this
    /// step, because the native library reports each change only once.
    pub fn refresh(&mut self) -> Result<()> {
        unsafe {
            check(ffi::ghostty_render_state_update(self.state, self.terminal))?;
            let mut dirty = ffi::RenderStateDirty::FALSE;
            check(ffi::ghostty_render_state_get(
                self.state,
                ffi::RenderStateData::DIRTY,
                out(&mut dirty),
            ))?;
            let mut placements = 0;
            check(ffi::ghostty_render_state_get(
                self.state,
                ffi::RenderStateData::IMAGE_PLACEMENTS_GENERATION,
                out(&mut placements),
            ))?;
            let view = self.read_view()?;
            let next = self.revisions.current + 1;
            let mut changed = false;
            if dirty == ffi::RenderStateDirty::FULL
                || self.revisions.rows.len() != usize::from(self.size.rows)
            {
                self.revisions.rows.clear();
                self.revisions
                    .rows
                    .resize(usize::from(self.size.rows), next);
                self.revisions.hashes.clear();
                self.revisions
                    .hashes
                    .resize(usize::from(self.size.rows), None);
                self.revisions.full = next;
                changed = true;
            } else if dirty == ffi::RenderStateDirty::PARTIAL {
                self.begin_rows()?;
                let mut dirty = Vec::new();
                let mut y = 0;
                while ffi::ghostty_render_state_row_iterator_next_dirty(self.rows, &mut y) {
                    dirty.push(usize::from(y));
                }
                let mut hashes = RowHashes::default();
                let known = std::mem::take(&mut self.revisions.hashes);
                self.visit_rows(
                    |y, _| dirty.contains(&(y as usize)) && known[y as usize].is_some(),
                    |y, cell| {
                        hashes.add(y, &cell);
                        Ok(())
                    },
                )?;
                self.revisions.hashes = known;
                let hashes = hashes.finish();
                for y in dirty {
                    let hash = hashes
                        .iter()
                        .find(|(row, _)| *row as usize == y)
                        .map(|(_, hash)| *hash);
                    if hash.is_none() || hash != self.revisions.hashes[y] {
                        self.revisions.rows[y] = next;
                        self.revisions.hashes[y] = hash;
                        changed = true;
                    }
                }
            }
            if placements != self.placements {
                self.placements = placements;
                self.revisions.images = next;
                changed = true;
            }
            if view != self.view {
                self.view = view;
                self.revisions.state = next;
                changed = true;
            }
            if changed {
                self.revisions.current = next;
            }
            check(ffi::ghostty_render_state_clean(self.state))
        }
    }

    fn begin_rows(&mut self) -> Result<()> {
        unsafe {
            check(ffi::ghostty_render_state_get(
                self.state,
                ffi::RenderStateData::ROW_ITERATOR,
                out(&mut self.rows),
            ))
        }
    }

    /// Visit cells of the rows that `select` accepts, using the last refresh.
    pub fn visit_rows(
        &mut self,
        mut select: impl FnMut(u32, u64) -> bool,
        mut visit: impl FnMut(u32, NativeCell<'_>) -> Result<()>,
    ) -> Result<()> {
        use ffi::RenderStateRowCellsData as Data;
        let colors = self.colors()?;
        self.begin_rows()?;
        let mut y = 0;
        // The state is never updated while its row/cell views are being read.
        unsafe {
            while ffi::ghostty_render_state_row_iterator_next(self.rows) {
                let row = y;
                y += 1;
                if !select(row, self.revisions.rows[row as usize]) {
                    continue;
                }
                check(ffi::ghostty_render_state_row_get(
                    self.rows,
                    ffi::RenderStateRowData::CELLS,
                    out(&mut self.cells),
                ))?;
                while ffi::ghostty_render_state_row_cells_next(self.cells) {
                    let mut style = ffi::Style::default();
                    let mut raw = ffi::Cell::default();
                    let mut selected = false;
                    for (key, value) in [
                        (Data::STYLE, out(&mut style)),
                        (Data::RAW, out(&mut raw)),
                        (Data::SELECTED, out(&mut selected)),
                    ] {
                        check(ffi::ghostty_render_state_row_cells_get(
                            self.cells, key, value,
                        ))?;
                    }
                    let mut wide = ffi::CellWide::NARROW;
                    check(ffi::ghostty_cell_get(
                        raw,
                        ffi::CellData::WIDE,
                        out(&mut wide),
                    ))?;
                    let mut fg = colors.foreground;
                    let mut bg = colors.background;
                    let mut explicit_background = false;
                    for (key, color) in [(Data::FG_COLOR, &mut fg), (Data::BG_COLOR, &mut bg)] {
                        let code =
                            ffi::ghostty_render_state_row_cells_get(self.cells, key, out(color));
                        if code != ffi::Result::NO_VALUE {
                            check(code)?;
                            explicit_background |= key == Data::BG_COLOR;
                        }
                    }
                    let underline_color = match i32::from(style.underline_color.tag) {
                        ffi::StyleColorTag::PALETTE => Some(rgb(
                            colors.palette[usize::from(style.underline_color.value.palette)]
                        )),
                        ffi::StyleColorTag::RGB => Some(rgb(style.underline_color.value.rgb)),
                        _ => None,
                    };
                    let mut buffer = ffi::Buffer {
                        ptr: self.text.as_mut_ptr(),
                        len: 0,
                        cap: self.text.capacity(),
                    };
                    let code = ffi::ghostty_render_state_row_cells_get(
                        self.cells,
                        Data::GRAPHEMES_UTF8,
                        out(&mut buffer),
                    );
                    if code == ffi::Result::OUT_OF_SPACE {
                        self.text.reserve(buffer.len);
                        buffer.ptr = self.text.as_mut_ptr();
                        buffer.cap = self.text.capacity();
                        check(ffi::ghostty_render_state_row_cells_get(
                            self.cells,
                            Data::GRAPHEMES_UTF8,
                            out(&mut buffer),
                        ))?;
                    } else {
                        check(code)?;
                    }
                    // The library writes exactly len initialized UTF-8 bytes.
                    let text = std::slice::from_raw_parts(buffer.ptr, buffer.len);
                    visit(
                        row,
                        NativeCell {
                            text: std::str::from_utf8(text).map_err(|e| e.to_string())?,
                            foreground: rgb(fg),
                            background: rgb(bg),
                            explicit_background,
                            underline_color,
                            flags: style.flags,
                            width: match wide {
                                ffi::CellWide::WIDE => 2,
                                ffi::CellWide::SPACER_TAIL | ffi::CellWide::SPACER_HEAD => 0,
                                _ => 1,
                            },
                            selected,
                        },
                    )?;
                }
            }
        }
        Ok(())
    }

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

    pub fn scroll(
        &mut self,
        tag: ffi::TerminalScrollViewportTag::Type,
        value: ffi::TerminalScrollViewportValue,
    ) -> Result<()> {
        let behavior = ffi::TerminalScrollViewport { tag, value };
        unsafe {
            check(ffi::ghostty_terminal_scroll_viewport(
                self.terminal,
                behavior,
            ))
        }
    }

    fn grid_ref(&self, [x, y]: [u32; 2]) -> Result<ffi::GridRef> {
        let mut grid_ref = ffi::GridRef {
            node: ptr::null_mut(),
            x: 0,
            y: 0,
        };
        let point = ffi::Point {
            tag: ffi::PointTag::SCREEN,
            value: ffi::PointValue {
                coordinate: ffi::PointCoordinate {
                    x: u16::try_from(x).map_err(|e| e.to_string())?,
                    y,
                },
            },
        };
        unsafe {
            check(ffi::ghostty_terminal_grid_ref(
                self.terminal,
                point,
                &mut grid_ref,
            ))?;
        }
        Ok(grid_ref)
    }

    /// Coordinates are columns and absolute rows, where row zero is the oldest
    /// retained line. The terminal then tracks the selection through scrolling.
    pub fn select(&mut self, unit: SelectionUnit, start: [u32; 2], end: [u32; 2]) -> Result<()> {
        let start = self.grid_ref(start)?;
        let mut selection = ffi::Selection {
            start,
            end: start,
            rectangle: false,
        };
        let code = match unit {
            SelectionUnit::Cells { rectangle } => {
                selection.end = self.grid_ref(end)?;
                selection.rectangle = rectangle;
                ffi::Result::SUCCESS
            }
            SelectionUnit::Word => {
                let mut options = ffi::sized!(ffi::TerminalSelectWordOptions);
                options.ref_ = start;
                unsafe {
                    ffi::ghostty_terminal_select_word(self.terminal, &options, &mut selection)
                }
            }
            SelectionUnit::Line => {
                let mut options = ffi::sized!(ffi::TerminalSelectLineOptions);
                options.ref_ = start;
                unsafe {
                    ffi::ghostty_terminal_select_line(self.terminal, &options, &mut selection)
                }
            }
        };
        if code == ffi::Result::NO_VALUE {
            return self.clear_selection();
        }
        check(code)?;
        self.set(ffi::TerminalOption::SELECTION, input(&selection))
    }

    pub fn clear_selection(&mut self) -> Result<()> {
        self.set(ffi::TerminalOption::SELECTION, ptr::null())
    }

    /// Plain text with wrapped lines joined, or an empty string without a selection.
    pub fn selection_text(&self) -> Result<String> {
        unsafe {
            let mut selection = std::mem::MaybeUninit::<ffi::Selection>::zeroed();
            let code = ffi::ghostty_terminal_get(
                self.terminal,
                ffi::TerminalData::SELECTION,
                selection.as_mut_ptr().cast(),
            );
            if code == ffi::Result::NO_VALUE {
                return Ok(String::new());
            }
            check(code)?;
            let mut formatter: ffi::Formatter = ptr::null_mut();
            check(ffi::ghostty_formatter_terminal_new(
                ptr::null(),
                &mut formatter,
                self.terminal,
            ))?;
            let result = format_text(formatter, &selection.assume_init());
            ffi::ghostty_formatter_free(formatter);
            result
        }
    }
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
    Cells { rectangle: bool },
    Word,
    Line,
}

/// Safety: the formatter's terminal must be live, and the selection must be current.
unsafe fn format_text(formatter: ffi::Formatter, selection: &ffi::Selection) -> Result<String> {
    unsafe {
        check(ffi::ghostty_formatter_set(
            formatter,
            ffi::FormatterOption::SELECTION,
            input(selection),
        ))?;
        check(ffi::ghostty_formatter_set(
            formatter,
            ffi::FormatterOption::UNWRAP,
            input(&true),
        ))?;
        let (mut data, mut len) = (ptr::null_mut(), 0);
        check(ffi::ghostty_formatter_format_alloc(
            formatter,
            ptr::null(),
            &mut data,
            &mut len,
        ))?;
        if data.is_null() {
            return Ok(String::new());
        }
        let text = String::from_utf8_lossy(std::slice::from_raw_parts(data, len)).into_owned();
        ffi::ghostty_free(ptr::null(), data, len);
        Ok(text)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
            if !self.images.is_null() {
                ffi::ghostty_render_state_image_iterator_free(self.images);
            }
            if !self.cells.is_null() {
                ffi::ghostty_render_state_row_cells_free(self.cells);
            }
            if !self.rows.is_null() {
                ffi::ghostty_render_state_row_iterator_free(self.rows);
            }
            if !self.state.is_null() {
                ffi::ghostty_render_state_free(self.state);
            }
            if !self.terminal.is_null() {
                ffi::ghostty_terminal_free(self.terminal);
            }
        }
    }
}
