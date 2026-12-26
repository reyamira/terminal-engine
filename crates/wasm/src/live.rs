use crate::{
    browser_key::{physical_key, unshifted_codepoint},
    packed::Packed,
    state::{KeyEvent, Limits, MouseEvent, Scroll, SelectionUnit, Size},
    terminal::Terminal,
};
use js_sys::{Reflect, Uint8Array, Uint32Array};
use wasm_bindgen::prelude::*;

const MAX_SCROLLBACK_LINES: f64 = 100_000.0;
const MAX_SCROLLBACK_BYTES: f64 = 256.0 * 1024.0 * 1024.0;
const DEFAULT_SCROLLBACK_BYTES: f64 = 64.0 * 1024.0 * 1024.0;
const MAX_IMAGE_BYTES: f64 = 256.0 * 1024.0 * 1024.0;

#[wasm_bindgen(typescript_custom_section)]
const OPTIONS: &str = r#"
/** Every limit defaults to off. Limits are fixed for the life of the terminal. */
export interface LiveTerminalOptions {
  /** Physical lines of history, at most 100,000. Ghostty prunes whole pages, so slightly more can remain. */
  scrollbackLines?: number;
  /** Memory cap for history. Defaults to 64 MiB when scrollbackLines is set; at most 256 MiB. */
  scrollbackBytes?: number;
  /** Decoded Kitty image storage. Zero disables the protocol; at most 256 MiB. */
  imageBytes?: number;
  /** Cell size in device pixels, used to size images. Defaults to 8 by 16. */
  cellWidth?: number;
  cellHeight?: number;
}
"#;

/// A process-free VT for an ordered stream of host output.
#[wasm_bindgen]
pub struct LiveTerminal {
    pub(crate) terminal: Terminal,
    scratch: Vec<u8>,
    packed: Packed,
    /// RGBA expansion of an image stored in another format.
    pixels: Vec<u8>,
}

fn js(error: String) -> JsError {
    JsError::new(&error)
}

fn modifier_bits(bits: u32) -> Result<u16, JsError> {
    if bits & !15 != 0 {
        return Err(JsError::new("unknown modifier bits"));
    }
    Ok(bits as u16)
}

fn input_text(encoded: &[u8]) -> Result<String, JsError> {
    std::str::from_utf8(encoded)
        .map(str::to_owned)
        .map_err(|error| JsError::new(&error.to_string()))
}

fn option(options: &JsValue, name: &str, default: f64, maximum: f64) -> Result<f64, JsError> {
    let value = Reflect::get(options, &name.into())
        .map_err(|_| JsError::new("terminal options must be an object"))?;
    if value.is_undefined() {
        return Ok(default);
    }
    match value.as_f64() {
        Some(value) if value.fract() == 0.0 && (0.0..=maximum).contains(&value) => Ok(value),
        _ => Err(JsError::new(&format!(
            "{name} must be an integer from 0 to {maximum}"
        ))),
    }
}

fn dimension(value: f64) -> Result<u16, JsError> {
    if value.fract() != 0.0 || !(1.0..=u16::MAX as f64).contains(&value) {
        return Err(JsError::new("expected a positive integer dimension"));
    }
    Ok(value as u16)
}

fn size(columns: f64, rows: f64, cell: (u32, u32)) -> Result<Size, JsError> {
    Ok(Size {
        columns: dimension(columns)?,
        rows: dimension(rows)?,
        cell_width: cell.0,
        cell_height: cell.1,
    })
}

#[wasm_bindgen]
impl LiveTerminal {
    #[wasm_bindgen(constructor)]
    pub fn new(columns: f64, rows: f64) -> Result<LiveTerminal, JsError> {
        Ok(Self::own(
            Terminal::new(size(columns, rows, (0, 0))?).map_err(js)?,
        ))
    }

    /// Opt in to bounded scrollback and Kitty images.
    #[wasm_bindgen(js_name = withOptions)]
    pub fn with_options(
        columns: f64,
        rows: f64,
        #[wasm_bindgen(unchecked_param_type = "LiveTerminalOptions")] options: &JsValue,
    ) -> Result<LiveTerminal, JsError> {
        let lines = option(options, "scrollbackLines", 0.0, MAX_SCROLLBACK_LINES)?;
        let bytes = if lines == 0.0 {
            0.0
        } else {
            DEFAULT_SCROLLBACK_BYTES
        };
        let limits = Limits {
            scrollback_lines: lines as usize,
            scrollback_bytes: option(options, "scrollbackBytes", bytes, MAX_SCROLLBACK_BYTES)?
                as usize,
            image_bytes: option(options, "imageBytes", 0.0, MAX_IMAGE_BYTES)? as u64,
        };
        let cell = (
            option(options, "cellWidth", 8.0, 256.0)? as u32,
            option(options, "cellHeight", 16.0, 256.0)? as u32,
        );
        Ok(Self::own(
            Terminal::with_limits(size(columns, rows, cell)?, limits).map_err(js)?,
        ))
    }

    #[wasm_bindgen(getter)]
    pub fn columns(&self) -> u32 {
        self.terminal.size.columns.into()
    }

    #[wasm_bindgen(getter)]
    pub fn rows(&self) -> u32 {
        self.terminal.size.rows.into()
    }

    /// Check the JS buffer before copying it into WebAssembly memory.
    pub fn feed(&mut self, output: &Uint8Array) -> Result<(), JsError> {
        let len = output.length() as usize;
        if len > 64 * 1024 {
            return Err(JsError::new("output chunk exceeds 64 KiB"));
        }
        self.scratch.resize(len, 0);
        output.copy_to(&mut self.scratch);
        self.terminal.write(&self.scratch).map_err(js)
    }

    pub fn resize(&mut self, columns: f64, rows: f64) -> Result<(), JsError> {
        self.terminal
            .resize(size(columns, rows, self.cell())?)
            .map_err(js)
    }

    /// Change the cell size in device pixels. Images resize; text does not reflow.
    #[wasm_bindgen(js_name = setCellSize)]
    pub fn set_cell_size(&mut self, width: u32, height: u32) -> Result<(), JsError> {
        if (width, height) == self.cell() {
            return Ok(());
        }
        let size = Size {
            cell_width: width,
            cell_height: height,
            ..self.terminal.size
        };
        self.terminal.resize(size).map_err(js)
    }

    /// Prepare the changes after `since`, a revision this caller finished drawing.
    /// Use zero for a complete frame. Returns 0 none, 1 state, 2 partial or 3 full.
    /// Prefer `FrameReader` from the SDK, which decodes the packed buffers.
    #[wasm_bindgen(js_name = updateFrame)]
    pub fn update_frame(&mut self, since: f64) -> Result<u32, JsError> {
        self.pixels = Vec::new();
        self.packed
            .update(&mut self.terminal, since as u64)
            .map(|change| change as u32)
            .map_err(js)
    }

    /// Borrowed view. Any later call into this WASM module can invalidate it.
    #[wasm_bindgen(js_name = frameHeader)]
    pub fn frame_header(&self) -> Uint32Array {
        // The views below borrow buffers that only updateFrame reallocates.
        unsafe { Uint32Array::view(&self.packed.header) }
    }

    /// Borrowed view of changed row indexes. See `frameHeader`.
    #[wasm_bindgen(js_name = frameRows)]
    pub fn frame_rows(&self) -> Uint32Array {
        unsafe { Uint32Array::view(&self.packed.rows) }
    }

    /// Borrowed view of changed cells. See `frameHeader`.
    #[wasm_bindgen(js_name = frameCells)]
    pub fn frame_cells(&self) -> Uint32Array {
        unsafe { Uint32Array::view(&self.packed.cells) }
    }

    /// Borrowed view of multi-codepoint text. See `frameHeader`.
    #[wasm_bindgen(js_name = frameClusters)]
    pub fn frame_clusters(&self) -> Uint32Array {
        unsafe { Uint32Array::view(&self.packed.clusters) }
    }

    /// Borrowed view of visible image placements. See `frameHeader`.
    #[wasm_bindgen(js_name = framePlacements)]
    pub fn frame_placements(&self) -> Uint32Array {
        unsafe { Uint32Array::view(&self.packed.placements) }
    }

    /// Width, height, and the low and high words of the pixel generation on the active screen.
    /// Returns undefined if this screen does not store the image. Switching screens
    /// can hide an image without deleting it. The same ID can name a different image there.
    #[wasm_bindgen(js_name = imageInfo)]
    pub fn image_info(&self, id: u32) -> Result<Option<Vec<u32>>, JsError> {
        self.terminal
            .with_image(id, |image| {
                Ok(vec![
                    image.width,
                    image.height,
                    image.generation as u32,
                    (image.generation >> 32) as u32,
                ])
            })
            .map_err(js)
    }

    /// Borrowed straight-alpha RGBA bytes for this ID on the active screen, or
    /// undefined if absent. Upload or copy them immediately.
    #[wasm_bindgen(js_name = imagePixels)]
    pub fn image_pixels(&mut self, id: u32) -> Result<Option<Uint8Array>, JsError> {
        let mut rgba = Vec::new();
        let native = self
            .terminal
            .with_image(id, |image| {
                if image.channels == 4 {
                    return Ok(Some(unsafe { Uint8Array::view(image.pixels) }));
                }
                rgba.reserve_exact(image.width as usize * image.height as usize * 4);
                for pixel in image.pixels.chunks_exact(usize::from(image.channels)) {
                    rgba.extend(match *pixel {
                        [luma] => [luma, luma, luma, 255],
                        [luma, alpha] => [luma, luma, luma, alpha],
                        [r, g, b] => [r, g, b, 255],
                        _ => unreachable!("channels are at most four"),
                    });
                }
                Ok(None)
            })
            .map_err(js)?;
        self.pixels = rgba;
        Ok(native.map(|view| view.unwrap_or_else(|| unsafe { Uint8Array::view(&self.pixels) })))
    }

    /// Advance animated images on the active screen using a monotonic millisecond clock.
    /// Returns the next frame time, or undefined when nothing plays on this screen.
    #[wasm_bindgen(js_name = tickImages)]
    pub fn tick_images(&mut self, now_ms: f64) -> Result<Option<f64>, JsError> {
        Ok(self
            .terminal
            .tick_images(now_ms as u64)
            .map_err(js)?
            .map(|next| next as f64))
    }

    /// Move the viewport by rows. Negative values show older output.
    pub fn scroll(&mut self, rows: i32) -> Result<(), JsError> {
        self.terminal.scroll(Scroll::Rows(rows)).map_err(js)
    }

    /// Put an absolute row at the top of the viewport. Row zero is the oldest line.
    #[wasm_bindgen(js_name = scrollToRow)]
    pub fn scroll_to_row(&mut self, row: u32) -> Result<(), JsError> {
        self.terminal.scroll(Scroll::To(row)).map_err(js)
    }

    /// Follow new output again.
    #[wasm_bindgen(js_name = scrollToBottom)]
    pub fn scroll_to_bottom(&mut self) -> Result<(), JsError> {
        self.terminal.scroll(Scroll::Bottom).map_err(js)
    }

    /// Select between two cells, inclusive. Rows are absolute, as in `scrollToRow`.
    pub fn select(
        &mut self,
        start_column: u32,
        start_row: u32,
        end_column: u32,
        end_row: u32,
        rectangle: bool,
    ) -> Result<(), JsError> {
        self.terminal
            .select(
                if rectangle {
                    SelectionUnit::Rectangle
                } else {
                    SelectionUnit::Cells
                },
                [start_column, start_row],
                [end_column, end_row],
            )
            .map_err(js)
    }

    /// Select the word at a cell. An empty cell clears the selection.
    #[wasm_bindgen(js_name = selectWord)]
    pub fn select_word(&mut self, column: u32, row: u32) -> Result<(), JsError> {
        self.terminal
            .select(SelectionUnit::Word, [column, row], [column, row])
            .map_err(js)
    }

    /// Select the whole logical line at a cell, including wrapped rows.
    #[wasm_bindgen(js_name = selectLine)]
    pub fn select_line(&mut self, column: u32, row: u32) -> Result<(), JsError> {
        self.terminal
            .select(SelectionUnit::Line, [column, row], [column, row])
            .map_err(js)
    }

    #[wasm_bindgen(js_name = clearSelection)]
    pub fn clear_selection(&mut self) -> Result<(), JsError> {
        self.terminal.clear_selection().map_err(js)
    }

    /// Selected plain text, including scrolled-out rows. Empty without a selection.
    #[wasm_bindgen(js_name = selectionText)]
    pub fn selection_text(&mut self) -> Result<String, JsError> {
        self.terminal.selection_text().map_err(js)
    }

    /// Whether the program enabled bracketed paste. Show this when the user reviews a paste.
    #[wasm_bindgen(getter, js_name = bracketedPaste)]
    pub fn bracketed_paste(&self) -> Result<bool, JsError> {
        self.terminal.bracketed_paste().map_err(js)
    }

    /// Encode a keyboard event with the live terminal modes. `code` and `key` are the
    /// `KeyboardEvent` values. `action` is `press`, `repeat` or `release`. Modifier bits are
    /// Shift 1, Control 2, Alt 4 and Meta 8. For committed text, pass empty `code` and `key`.
    /// An empty result means that the program did not request this event.
    #[wasm_bindgen(js_name = encodeKey)]
    pub fn encode_key(
        &mut self,
        code: &str,
        key: &str,
        action: &str,
        modifiers: u32,
        consumed_modifiers: u32,
        text: &str,
    ) -> Result<String, JsError> {
        let event = KeyEvent {
            action,
            key: physical_key(code, key),
            modifiers: modifier_bits(modifiers)?,
            consumed_modifiers: modifier_bits(consumed_modifiers)?,
            unshifted_codepoint: unshifted_codepoint(key, modifiers),
            text,
        };
        input_text(self.terminal.encode_key(event).map_err(js)?)
    }

    /// Encode a mouse event with the live terminal modes. `action` is `press`, `release` or
    /// `move`. `button` is `left`, `middle`, `right`, `none` or `wheel_` and a direction.
    /// Fractions locate the pointer within its cell, from zero to below one.
    /// Pass every press and release. An empty result means that there is nothing to send.
    #[wasm_bindgen(js_name = encodeMouse)]
    #[allow(clippy::too_many_arguments)]
    pub fn encode_mouse(
        &mut self,
        action: &str,
        button: &str,
        column: u32,
        row: u32,
        column_fraction: f64,
        row_fraction: f64,
        modifiers: u32,
    ) -> Result<String, JsError> {
        let event = MouseEvent {
            action,
            button,
            // A resize can leave the pointer outside the new grid.
            column: column.min(self.columns() - 1),
            row: row.min(self.rows() - 1),
            fraction: [column_fraction, row_fraction],
            modifiers: modifier_bits(modifiers)?,
        };
        let report = self.terminal.encode_mouse(event).map_err(js)?;
        // The oldest report form holds raw bytes above 127, which are not text.
        input_text(if report.starts_with(b"\x1b[M") {
            b""
        } else {
            report
        })
    }

    /// Encode a paste that the user approved. Fails if bracketed paste changed after
    /// `reviewedBracketed` was shown. Control characters that act as keys become spaces.
    #[wasm_bindgen(js_name = encodePaste)]
    pub fn encode_paste(
        &mut self,
        text: String,
        reviewed_bracketed: bool,
    ) -> Result<String, JsError> {
        let mut text = text.into_bytes();
        input_text(
            self.terminal
                .encode_paste(&mut text, reviewed_bracketed)
                .map_err(js)?,
        )
    }

    pub fn frame(&mut self) -> Result<String, JsError> {
        let frame = self
            .terminal
            .frame(0.0, None)
            .map_err(|e| JsError::new(&e))?;
        serde_json::to_string(&frame).map_err(|e| JsError::new(&e.to_string()))
    }
}

impl LiveTerminal {
    fn own(terminal: Terminal) -> Self {
        Self {
            terminal,
            scratch: Vec::new(),
            packed: Packed::default(),
            pixels: Vec::new(),
        }
    }

    fn cell(&self) -> (u32, u32) {
        (
            self.terminal.size.cell_width,
            self.terminal.size.cell_height,
        )
    }
}
