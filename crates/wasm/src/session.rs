//! The live terminal interface on a native engine session, whose frames, images and
//! selection the native renderer draws directly.
use crate::state::{
    Image, KeyEvent, Limits, MouseEvent, NativeCell, PLACEMENT_WORDS, Result, Revisions, RowHashes,
    Scroll, SelectionUnit, Size, ViewState,
};
use libghostty_vt_sys as ffi;
use terminal_engine::{
    CellPosition, FrameCell, KeyAction, KeyInput, MouseInput, PhysicalKey, ScrollNavigation,
    SelectionUnit as Unit, Session, SessionOptions,
};
use web_time::Instant;

pub struct Terminal {
    pub session: Session,
    pub size: Size,
    pub revisions: Revisions,
    pub view: ViewState,
    /// The native revision of each row at the last refresh.
    seen: Vec<u64>,
    placements: Option<u64>,
}

fn error(error: terminal_engine::Error) -> String {
    error.to_string()
}

fn rgb(color: u32) -> [u8; 3] {
    [(color >> 16) as u8, (color >> 8) as u8, color as u8]
}

/// Native frames contain display colors. Undo inverse, faint and invisible, which
/// packed frames report as flags instead.
fn cell(cell: &FrameCell) -> NativeCell<'_> {
    let display = cell.pre_faint_foreground.unwrap_or(cell.fg);
    let (foreground, background) = if cell.inverse {
        (cell.bg, display)
    } else {
        (display, cell.bg)
    };
    let underline = match cell.underline {
        "single" => 1,
        "double" => 2,
        "curly" => 3,
        "dotted" => 4,
        "dashed" => 5,
        _ => 0,
    };
    let flags = [
        cell.bold,
        cell.italic,
        cell.faint,
        cell.blink,
        cell.inverse,
        cell.invisible,
        cell.strikethrough,
        cell.overline,
    ]
    .into_iter()
    .enumerate()
    .fold(underline << 8, |flags, (bit, on)| {
        flags | u16::from(on) << bit
    });
    NativeCell {
        // The native frame fills blank cells with a space.
        text: if cell.text == " " { "" } else { &cell.text },
        foreground: rgb(foreground),
        background: rgb(background),
        explicit_background: cell.background_explicit,
        underline_color: cell.underline_color.map(rgb),
        flags,
        width: cell.width,
        selected: cell.selected,
    }
}

impl Terminal {
    pub fn new(size: Size) -> Result<Self> {
        Self::with_limits(size, Limits::default())
    }

    pub fn with_limits(size: Size, limits: Limits) -> Result<Self> {
        // Native sessions always have a cell size.
        let size = Size {
            cell_width: size.cell_width.max(1),
            cell_height: size.cell_height.max(1),
            ..size
        };
        size.validate_grid()?;
        let mut options = SessionOptions::default();
        options.columns = size.columns.into();
        options.rows = size.rows.into();
        options.cell_width = size.cell_width;
        options.cell_height = size.cell_height;
        options.shell_integration = false;
        options.title_report_enabled = false;
        options.clipboard_write_max_bytes = 0;
        // The same defaults as the small module. Hosts change them with OSC 4, 10 and 11.
        options.theme.background = Some(0);
        options.scrollback_max_lines = Some(limits.scrollback_lines);
        options.scrollback_max_bytes = Some(limits.scrollback_bytes);
        options.image_storage_limit = limits.image_bytes;
        // The unlimited default would need a temporary file.
        options.event_retention = Some(0);
        Ok(Self {
            session: Session::replay(options).map_err(error)?,
            size,
            revisions: Revisions::default(),
            view: ViewState::default(),
            seen: Vec::new(),
            placements: None,
        })
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.session.feed(bytes).map_err(error)
    }

    pub fn resize(&mut self, size: Size) -> Result<()> {
        let size = Size {
            cell_width: size.cell_width.max(1),
            cell_height: size.cell_height.max(1),
            ..size
        };
        size.validate_grid()?;
        self.session
            .resize(
                size.columns.into(),
                size.rows.into(),
                size.cell_width,
                size.cell_height,
            )
            .map_err(error)?;
        self.size = size;
        Ok(())
    }

    /// Record what changed since the last refresh. The native renderer keeps its own
    /// position in the same frame, so drawing and reading do not disturb each other.
    pub fn refresh(&mut self) -> Result<()> {
        self.session.frame().map_err(error)?;
        let modes = self.session.input_modes().map_err(error)?;
        let info = self.session.info();
        let frame = self.session.frame().map_err(error)?;
        let next = self.revisions.current + 1;
        let mut changed = false;
        let rows = usize::from(self.size.rows);
        let lines = &frame.lines[..rows.min(frame.lines.len())];
        if self.seen.len() != rows
            || (rows > 1
                && lines
                    .iter()
                    .zip(&self.seen)
                    .all(|(line, seen)| line.revision != *seen))
        {
            self.revisions.rows = vec![next; rows];
            self.revisions.hashes = vec![None; rows];
            self.revisions.full = next;
            changed = true;
        } else {
            for (y, line) in lines.iter().enumerate() {
                if line.revision == self.seen[y] {
                    continue;
                }
                let known = &mut self.revisions.hashes[y];
                let hash = known.and_then(|_| {
                    let mut hashes = RowHashes::default();
                    for item in &line.cells {
                        hashes.add(y as u32, &cell(item));
                    }
                    hashes.finish().first().map(|(_, hash)| *hash)
                });
                if hash.is_none() || hash != *known {
                    *known = hash;
                    self.revisions.rows[y] = next;
                    changed = true;
                }
            }
        }
        self.seen.clear();
        self.seen.extend(lines.iter().map(|line| line.revision));
        if self.placements != Some(frame.image_placements_generation) {
            self.placements = Some(frame.image_placements_generation);
            self.revisions.images = next;
            changed = true;
        }
        let mouse = if modes.any_mouse {
            4
        } else if modes.button_mouse {
            3
        } else if modes.normal_mouse {
            2
        } else {
            u32::from(modes.x10_mouse)
        };
        let cursor = &frame.cursor;
        let inside = cursor.column < frame.columns && cursor.row < frame.rows;
        let view = ViewState {
            foreground: rgb(frame.foreground),
            background: rgb(frame.background),
            cursor: if inside {
                [cursor.column as u16, cursor.row as u16]
            } else {
                [0, 0]
            },
            cursor_visible: cursor.visible && inside,
            cursor_blinking: cursor.blink,
            cursor_wide_tail: inside && cursor.wide_tail,
            cursor_style: match cursor.style {
                "bar" => ffi::CursorStyle::BAR,
                "underline" => ffi::CursorStyle::UNDERLINE,
                "hollow" | "block_hollow" => ffi::CursorStyle::BLOCK_HOLLOW,
                _ => ffi::CursorStyle::BLOCK,
            },
            cursor_color: cursor.color.map(rgb),
            scroll_total: info.scrollback_rows + frame.rows,
            scroll_offset: info.scrollback_rows - info.viewport_offset,
            modes: u32::from(modes.alternate_screen)
                | u32::from(modes.bracketed_paste) << 1
                | u32::from(modes.cursor_keys) << 2
                | u32::from(modes.alternate_scroll) << 3
                | mouse << 4
                | u32::from(modes.sgr_mouse) << 7,
        };
        if view != self.view {
            self.view = view;
            self.revisions.state = next;
            changed = true;
        }
        if changed {
            self.revisions.current = next;
        }
        Ok(())
    }

    /// Visit cells of the rows that `select` accepts, using the last refresh.
    pub fn visit_rows(
        &mut self,
        mut select: impl FnMut(u32, u64) -> bool,
        mut visit: impl FnMut(u32, NativeCell<'_>) -> Result<()>,
    ) -> Result<()> {
        let frame = self.session.frame().map_err(error)?;
        for (y, (line, revision)) in frame.lines.iter().zip(&self.revisions.rows).enumerate() {
            if select(y as u32, *revision) {
                for item in &line.cells {
                    visit(y as u32, cell(item))?;
                }
            }
        }
        Ok(())
    }

    /// Append the visible placements in paint order.
    pub fn placements(&mut self, words: &mut Vec<u32>) -> Result<()> {
        words.clear();
        for image in &self.session.frame().map_err(error)?.placements {
            let layer = match image.layer {
                "below_background" => 0,
                "below_text" => 1,
                _ => 2,
            };
            words.extend([
                image.image_id,
                layer,
                image.z as u32,
                image.column as u32,
                image.row as u32,
                image.offset_x,
                image.offset_y,
                image.width,
                image.height,
                image.source_x,
                image.source_y,
                image.source_width,
                image.source_height,
                image.placement_id,
                image.generation as u32,
                (image.generation >> 32) as u32,
            ]);
        }
        let (rows, _) = words.as_chunks_mut::<PLACEMENT_WORDS>();
        rows.sort_by_key(|row| (row[1], row[2] as i32, row[0]));
        Ok(())
    }

    /// The current pixels of a stored image, or `None` after deletion or eviction.
    pub fn with_image<R>(
        &self,
        id: u32,
        read: impl FnOnce(Image<'_>) -> Result<R>,
    ) -> Result<Option<R>> {
        let result = self.session.with_image(id, |image| {
            read(Image {
                width: image.width,
                height: image.height,
                generation: image.generation,
                channels: (image.pixels.len() / (image.width as usize * image.height as usize))
                    as u8,
                pixels: image.pixels,
            })
        });
        match result {
            Ok(value) => value.map(Some),
            // The session reports a missing image as an error.
            Err(_) => Ok(None),
        }
    }

    /// Advance animations. The session keeps its own clock, so the caller's time
    /// only places the returned deadline.
    pub fn tick_images(&mut self, now_ms: u64) -> Result<Option<u64>> {
        self.session.tick().map_err(error)?;
        Ok(self
            .session
            .next_deadline()
            .map(|due| now_ms + due.saturating_duration_since(Instant::now()).as_millis() as u64))
    }

    pub fn scroll(&mut self, scroll: Scroll) -> Result<()> {
        self.session
            .scroll(match scroll {
                Scroll::Rows(delta) => ScrollNavigation::Delta {
                    delta: delta.into(),
                },
                Scroll::To(row) => ScrollNavigation::Row { row: row.into() },
                Scroll::Bottom => ScrollNavigation::Bottom,
            })
            .map_err(error)
    }

    /// Coordinates are columns and absolute rows, as in the small backend.
    pub fn select(&mut self, unit: SelectionUnit, start: [u32; 2], end: [u32; 2]) -> Result<()> {
        let unit = match unit {
            SelectionUnit::Cells => Unit::Cells,
            SelectionUnit::Rectangle => Unit::Rectangle,
            SelectionUnit::Word => Unit::Word,
            SelectionUnit::Line => Unit::Line,
        };
        let at = |[column, row]: [u32; 2]| CellPosition { column, row };
        self.session
            .select_retained(unit, at(start), at(end))
            .map_err(error)
    }

    pub fn clear_selection(&mut self) -> Result<()> {
        self.session.clear_selection().map_err(error)
    }

    pub fn selection_text(&mut self) -> Result<String> {
        self.session.selection_text().map_err(error)
    }

    pub fn bracketed_paste(&self) -> Result<bool> {
        Ok(self.session.input_modes().map_err(error)?.bracketed_paste)
    }

    pub fn encode_key(&mut self, event: KeyEvent<'_>) -> Result<&[u8]> {
        self.session
            .encode_key(KeyInput {
                action: match event.action {
                    "press" => KeyAction::Press,
                    "repeat" => KeyAction::Repeat,
                    "release" => KeyAction::Release,
                    _ => return Err("key action must be press, repeat, or release".into()),
                },
                physical_key: PhysicalKey::try_from(event.key)
                    .map_err(|key| format!("unknown key {key}"))?,
                modifiers: event.modifiers.into(),
                consumed_modifiers: event.consumed_modifiers.into(),
                unshifted_codepoint: event.unshifted_codepoint,
                text: event.text.into(),
                composing: false,
            })
            .map_err(error)
    }

    pub fn encode_mouse(&mut self, event: MouseEvent<'_>) -> Result<&[u8]> {
        self.session
            .encode_mouse(MouseInput {
                action: event.action.into(),
                button: event.button.into(),
                column: event.column,
                row: event.row,
                column_fraction: event.fraction[0],
                row_fraction: event.fraction[1],
                modifiers: event.modifiers.into(),
            })
            .map_err(error)
    }

    pub fn encode_paste(&mut self, text: &mut [u8], reviewed_bracketed: bool) -> Result<&[u8]> {
        self.session
            .encode_paste(text, reviewed_bracketed)
            .map_err(error)
    }
}
