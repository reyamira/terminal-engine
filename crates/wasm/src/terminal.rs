//! Owns the native VT handles. No callbacks, PTY, filesystem or browser grants.
use crate::recording::Size;
use libghostty_vt_sys as ffi;
use serde::Serialize;
use std::{ffi::c_void, ptr};

type Result<T, E = String> = std::result::Result<T, E>;

pub struct Terminal {
    terminal: ffi::Terminal,
    state: ffi::RenderState,
    rows: ffi::RenderStateRowIterator,
    cells: ffi::RenderStateRowCells,
    pub size: Size,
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

fn check(code: ffi::Result::Type) -> Result<()> {
    if code == ffi::Result::SUCCESS {
        Ok(())
    } else {
        Err(format!("Ghostty VT error {code}"))
    }
}

fn out<T>(value: &mut T) -> *mut c_void {
    ptr::from_mut(value).cast()
}
fn input<T>(value: &T) -> *const c_void {
    ptr::from_ref(value).cast()
}
fn rgb(color: ffi::ColorRgb) -> [u8; 3] {
    [color.r, color.g, color.b]
}

impl Terminal {
    pub fn new(size: Size) -> Result<Self> {
        size.validate_grid()?;
        let mut this = Self {
            terminal: ptr::null_mut(),
            state: ptr::null_mut(),
            rows: ptr::null_mut(),
            cells: ptr::null_mut(),
            size,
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
                input(&0usize),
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
            let images = ffi::ghostty_terminal_set(
                this.terminal,
                ffi::TerminalOption::KITTY_IMAGE_STORAGE_LIMIT,
                input(&0u64),
            );
            if images != ffi::Result::UNSUPPORTED {
                check(images)?;
            }
            check(ffi::ghostty_render_state_new(ptr::null(), &mut this.state))?;
            check(ffi::ghostty_render_state_row_iterator_new(
                ptr::null(),
                &mut this.rows,
            ))?;
            check(ffi::ghostty_render_state_row_cells_new(
                ptr::null(),
                &mut this.cells,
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

    pub fn frame(&mut self, position_ms: f64, exit_code: Option<i32>) -> Result<Frame> {
        // The state is never updated while its row/cell views are being read.
        unsafe {
            check(ffi::ghostty_render_state_update(self.state, self.terminal))?;
            let mut colors = ffi::sized!(ffi::RenderStateColors);
            check(ffi::ghostty_render_state_get(
                self.state,
                ffi::RenderStateData::COLORS,
                out(&mut colors),
            ))?;
            let mut cursor = ffi::sized!(ffi::RenderStateCursor);
            check(ffi::ghostty_render_state_get(
                self.state,
                ffi::RenderStateData::CURSOR,
                out(&mut cursor),
            ))?;
            check(ffi::ghostty_render_state_get(
                self.state,
                ffi::RenderStateData::ROW_ITERATOR,
                out(&mut self.rows),
            ))?;
            let mut rows = Vec::with_capacity(usize::from(self.size.rows));
            let mut text = Vec::with_capacity(64);
            while ffi::ghostty_render_state_row_iterator_next(self.rows) {
                check(ffi::ghostty_render_state_row_get(
                    self.rows,
                    ffi::RenderStateRowData::CELLS,
                    out(&mut self.cells),
                ))?;
                let mut row = Vec::with_capacity(usize::from(self.size.columns));
                while ffi::ghostty_render_state_row_cells_next(self.cells) {
                    let mut style = ffi::Style::default();
                    check(ffi::ghostty_render_state_row_cells_get(
                        self.cells,
                        ffi::RenderStateRowCellsData::STYLE,
                        out(&mut style),
                    ))?;
                    let mut raw = ffi::Cell::default();
                    check(ffi::ghostty_render_state_row_cells_get(
                        self.cells,
                        ffi::RenderStateRowCellsData::RAW,
                        out(&mut raw),
                    ))?;
                    let mut wide = ffi::CellWide::NARROW;
                    check(ffi::ghostty_cell_get(
                        raw,
                        ffi::CellData::WIDE,
                        out(&mut wide),
                    ))?;
                    let mut fg = colors.foreground;
                    let mut bg = colors.background;
                    let mut explicit_background = false;
                    for (key, color) in [
                        (ffi::RenderStateRowCellsData::FG_COLOR, &mut fg),
                        (ffi::RenderStateRowCellsData::BG_COLOR, &mut bg),
                    ] {
                        let code =
                            ffi::ghostty_render_state_row_cells_get(self.cells, key, out(color));
                        if code != ffi::Result::NO_VALUE {
                            check(code)?;
                            explicit_background |= key == ffi::RenderStateRowCellsData::BG_COLOR;
                        }
                    }
                    let mut buffer = ffi::Buffer {
                        ptr: text.as_mut_ptr(),
                        len: 0,
                        cap: text.capacity(),
                    };
                    let code = ffi::ghostty_render_state_row_cells_get(
                        self.cells,
                        ffi::RenderStateRowCellsData::GRAPHEMES_UTF8,
                        out(&mut buffer),
                    );
                    if code == ffi::Result::OUT_OF_SPACE {
                        text.reserve(buffer.len);
                        buffer.ptr = text.as_mut_ptr();
                        buffer.cap = text.capacity();
                        check(ffi::ghostty_render_state_row_cells_get(
                            self.cells,
                            ffi::RenderStateRowCellsData::GRAPHEMES_UTF8,
                            out(&mut buffer),
                        ))?;
                    } else {
                        check(code)?;
                    }
                    // The library writes exactly len initialized UTF-8 bytes.
                    let grapheme = std::slice::from_raw_parts(buffer.ptr, buffer.len);
                    let text = std::str::from_utf8(grapheme)
                        .map_err(|e| e.to_string())?
                        .to_owned();
                    row.push(Cell {
                        text,
                        foreground: rgb(fg),
                        background: rgb(bg),
                        explicit_background,
                        flags: style.flags,
                        width: match wide {
                            ffi::CellWide::WIDE => 2,
                            ffi::CellWide::SPACER_TAIL | ffi::CellWide::SPACER_HEAD => 0,
                            _ => 1,
                        },
                    });
                }
                rows.push(row);
            }
            check(ffi::ghostty_render_state_clean(self.state))?;
            Ok(Frame {
                columns: self.size.columns,
                rows: self.size.rows,
                cells: rows,
                default_background: rgb(colors.background),
                cursor: (cursor.visible && cursor.viewport_has_value)
                    .then_some([cursor.viewport_x, cursor.viewport_y]),
                position_ms,
                exit_code,
            })
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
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
