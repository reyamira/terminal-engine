use super::rgb;
use crate::{
    Result, images,
    model::{Cursor, Frame, FrameCell, FrameOptions, FrameRow},
};
use libghostty_vt::{
    Terminal,
    color::Rgb,
    render::{CellIterator, Dirty, Overscan, RenderState, RowIterator},
    screen::CellWide,
    style::{StyleColor, Underline},
    terminal::CursorStyle,
};

fn mouse_shape(shape: libghostty_vt::mouse::Shape) -> Result<&'static str> {
    use libghostty_vt::mouse::Shape;
    Ok(match shape {
        Shape::Default => "default",
        Shape::ContextMenu => "context-menu",
        Shape::Help => "help",
        Shape::Pointer => "pointer",
        Shape::Progress => "progress",
        Shape::Wait => "wait",
        Shape::Cell => "cell",
        Shape::Crosshair => "crosshair",
        Shape::Text => "text",
        Shape::VerticalText => "vertical-text",
        Shape::Alias => "alias",
        Shape::Copy => "copy",
        Shape::Move => "move",
        Shape::NoDrop => "no-drop",
        Shape::NotAllowed => "not-allowed",
        Shape::Grab => "grab",
        Shape::Grabbing => "grabbing",
        Shape::AllScroll => "all-scroll",
        Shape::ColResize => "col-resize",
        Shape::RowResize => "row-resize",
        Shape::NResize => "n-resize",
        Shape::EResize => "e-resize",
        Shape::SResize => "s-resize",
        Shape::WResize => "w-resize",
        Shape::NeResize => "ne-resize",
        Shape::NwResize => "nw-resize",
        Shape::SeResize => "se-resize",
        Shape::SwResize => "sw-resize",
        Shape::EwResize => "ew-resize",
        Shape::NsResize => "ns-resize",
        Shape::NeswResize => "nesw-resize",
        Shape::NwseResize => "nwse-resize",
        Shape::ZoomIn => "zoom-in",
        Shape::ZoomOut => "zoom-out",
        _ => return Err("unsupported native mouse pointer shape".into()),
    })
}

/// Native dirty flags are consumed by the first observer. Keep the last change
/// per row so slower observers can catch up without decoding every cell.
pub(crate) struct SharedRows<'a> {
    pub stamps: &'a mut Vec<u64>,
    pub current: u64,
    pub previous: Option<u64>,
}

/// Refresh metadata on ingestion. Only a frame request consumes dirty rows.
#[derive(Default)]
pub(crate) struct RenderUpdate<'a> {
    pub revision: u64,
    pub force: bool,
    pub screen_changed: bool,
    pub capture: Option<FrameOptions>,
    pub shared: Option<SharedRows<'a>>,
}

/// Per-consumer storage. Native render state belongs to the terminal, not the consumer.
pub struct Renderer {
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    scratch: FrameCell,
    pub images: images::Images,
    pub frame: Frame,
}

impl Renderer {
    pub fn new() -> Result<Self> {
        Ok(Self {
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            scratch: FrameCell::default(),
            images: images::Images::new()?,
            frame: Frame {
                image_screen: 1,
                ..Frame::default()
            },
        })
    }

    pub(crate) fn scratch_capacity_bytes(&self) -> usize {
        self.scratch.text.capacity()
    }

    fn set_overscan(native: &mut RenderState<'static>, options: FrameOptions) -> Result<()> {
        let current = native.overscan_request()?;
        if current.above != options.overscan_above || current.below != options.overscan_below {
            native.set_overscan(Overscan {
                above: options.overscan_above,
                below: options.overscan_below,
            })?;
        }
        Ok(())
    }

    pub fn update(
        &mut self,
        terminal: &Terminal<'static, 'static>,
        native: &mut RenderState<'static>,
        update: RenderUpdate<'_>,
    ) -> Result<()> {
        let RenderUpdate {
            revision,
            force,
            screen_changed,
            capture,
            mut shared,
        } = update;
        if let Some(options) = capture {
            Self::set_overscan(native, options)?;
        }
        self.frame.synchronized_output = terminal.mode(libghostty_vt::mode::Mode::SYNC_OUTPUT)?;
        self.frame.mouse_shape = mouse_shape(terminal.mouse_shape()?)?;
        let snapshot = native.update(terminal)?;
        let columns = u32::from(snapshot.cols()?);
        let rows = u32::from(snapshot.rows()?);
        let dimensions_changed = columns != self.frame.columns || rows != self.frame.rows;
        let captured = snapshot.overscan()?;
        let capture_changed = captured.above != self.frame.overscan_above
            || captured.below != self.frame.overscan_below;
        let colors = snapshot.colors()?;
        let (background, foreground) = (rgb(colors.background), rgb(colors.foreground));
        // Cells store resolved colors, but Ghostty does not report rows as dirty
        // when only the default colors change.
        let recolored = background != self.frame.background || foreground != self.frame.foreground;
        if force || screen_changed || dimensions_changed || capture_changed || recolored {
            snapshot.set_dirty(Dirty::Full)?;
        }
        self.images.update(
            &snapshot,
            terminal,
            screen_changed || dimensions_changed || capture_changed,
            &mut self.frame.placements,
        )?;
        if screen_changed {
            self.frame.image_screen = self.frame.image_screen.wrapping_add(1);
        }
        self.frame.image_storage_generation = self.images.storage_generation;
        self.frame.image_placements_generation = self.images.generation.unwrap_or(0);
        self.frame.columns = columns;
        self.frame.rows = rows;
        self.frame.overscan_above = captured.above;
        self.frame.overscan_below = captured.below;
        self.frame.background = background;
        self.frame.foreground = foreground;
        // Native dirty flags accumulate until a frame client consumes the rows.
        if capture.is_some() {
            let dirty_state = snapshot.dirty()?;
            self.frame
                .lines
                .resize_with(rows as usize, FrameRow::default);
            self.frame.overscan_lines.resize_with(
                usize::from(captured.above) + usize::from(captured.below),
                FrameRow::default,
            );
            let mut rows_iter = self.rows.update(&snapshot)?;
            let compare = shared.is_some();
            if let Some(history) = &mut shared {
                history.stamps.resize(
                    rows as usize + self.frame.overscan_lines.len(),
                    history.current,
                );
            }
            let mut position = 0;
            loop {
                let row = if let Some(history) = &mut shared {
                    let Some(row) = rows_iter.next() else { break };
                    let stamp = &mut history.stamps[position];
                    position += 1;
                    if dirty_state == Dirty::Full
                        || (dirty_state == Dirty::Partial && row.dirty()?)
                    {
                        *stamp = history.current;
                    }
                    if history
                        .previous
                        .is_some_and(|last| *stamp <= last && last <= history.current)
                    {
                        continue;
                    }
                    row
                } else {
                    let Some((_, row)) = rows_iter.next_dirty() else {
                        break;
                    };
                    row
                };
                let viewport_y = row.viewport_y()?;
                let line = if viewport_y >= 0 && viewport_y < rows as i32 {
                    &mut self.frame.lines[viewport_y as usize]
                } else {
                    let index = if viewport_y < 0 {
                        viewport_y + i32::from(captured.above)
                    } else {
                        i32::from(captured.above) + viewport_y - rows as i32
                    };
                    let Some(line) = usize::try_from(index)
                        .ok()
                        .and_then(|index| self.frame.overscan_lines.get_mut(index))
                    else {
                        return Err("native overscan row lies outside the captured range".into());
                    };
                    line
                };
                let index =
                    (viewport_y >= 0 && viewport_y < rows as i32).then_some(viewport_y as u32);
                let id = Some(row.id()?);
                let wrapped = row.raw_row().and_then(|r| r.is_wrapped())?;
                let mut row_changed = !compare
                    || line.index != index
                    || line.viewport_y != viewport_y
                    || line.id != id
                    || line.wrapped != wrapped
                    || line.cells.len() != columns as usize;
                line.index = index;
                line.viewport_y = viewport_y;
                line.id = id;
                line.wrapped = wrapped;
                line.cells.resize_with(columns as usize, FrameCell::default);
                let selection = row.selection()?;
                let mut cells_iter = self.cells.update(row)?;
                let mut column = 0usize;
                while let Some(cell) = cells_iter.next() {
                    if column >= columns as usize {
                        break;
                    }
                    let target = &mut self.scratch;
                    target.width = match cell.raw_cell().and_then(|c| c.wide())? {
                        CellWide::Narrow => 1,
                        CellWide::Wide => 2,
                        CellWide::SpacerTail | CellWide::SpacerHead => 0,
                    };
                    let style = cell.style()?;
                    let mut fg = cell.fg_color()?.unwrap_or(colors.foreground);
                    let background = cell.bg_color()?;
                    let mut bg = background.unwrap_or(colors.background);
                    if style.inverse {
                        std::mem::swap(&mut fg, &mut bg);
                    }
                    target.pre_faint_foreground = (style.faint || style.invisible).then(|| rgb(fg));
                    // Erased cells keep their SGR background without a style.
                    target.background_explicit = background.is_some();
                    if style.faint {
                        fg = Rgb {
                            r: fg.r / 2,
                            g: fg.g / 2,
                            b: fg.b / 2,
                        };
                    }
                    if style.invisible {
                        fg = bg;
                    }
                    target.fg = rgb(fg);
                    target.bg = rgb(bg);
                    cell.graphemes_utf8(&mut target.text)?;
                    if target.width == 0 {
                        target.text.clear();
                    } else if target.text.is_empty() {
                        target.text.push(' ');
                    }
                    target.bold = style.bold;
                    target.italic = style.italic;
                    target.faint = style.faint;
                    target.blink = style.blink;
                    target.inverse = style.inverse;
                    target.invisible = style.invisible;
                    target.strikethrough = style.strikethrough;
                    target.overline = style.overline;
                    target.underline = match style.underline {
                        Underline::None => "none",
                        Underline::Single => "single",
                        Underline::Double => "double",
                        Underline::Curly => "curly",
                        Underline::Dotted => "dotted",
                        Underline::Dashed => "dashed",
                        _ => return Err("unsupported native underline style".into()),
                    };
                    target.underline_color = match style.underline_color {
                        StyleColor::None => None,
                        StyleColor::Rgb(color) => Some(rgb(color)),
                        StyleColor::Palette(index) => Some(rgb(colors.palette[index.0 as usize])),
                    };
                    target.selected = selection.as_ref().is_some_and(|range| {
                        column >= range.start_x as usize && column <= range.end_x as usize
                    });
                    target.image_placeholder = target.text.starts_with('\u{10eeee}');
                    if !compare || self.scratch != line.cells[column] {
                        let target = &mut line.cells[column];
                        std::mem::swap(&mut self.scratch, target);
                        // Keep one native UTF-8 decode buffer. New cell strings
                        // use their exact byte length, not String's minimum
                        // growth capacity; existing cell allocations are reused.
                        std::mem::swap(&mut self.scratch.text, &mut target.text);
                        if target.text.capacity() < self.scratch.text.len() {
                            target.text = self.scratch.text.clone();
                        } else {
                            target.text.clear();
                            target.text.push_str(&self.scratch.text);
                        }
                        row_changed = true;
                    }
                    column += 1;
                }
                if row_changed {
                    line.revision = revision;
                }
            }
        }
        let cursor = snapshot.cursor()?;
        self.frame.cursor = Cursor {
            column: cursor.viewport.map_or(0, |point| point.x.into()),
            row: cursor.viewport.map_or(0, |point| point.y.into()),
            visible: cursor.visible && cursor.viewport.is_some(),
            style: match cursor.visual_style {
                CursorStyle::Block => "block",
                CursorStyle::Bar => "bar",
                CursorStyle::Underline => "underline",
                CursorStyle::BlockHollow => "hollow",
                _ => return Err("unsupported native cursor style".into()),
            },
            blink: cursor.blinking,
            color: snapshot.cursor_color()?.map(rgb),
            password_input: cursor.password_input,
            wide_tail: cursor.viewport.is_some_and(|point| point.at_wide_tail),
        };
        if capture.is_some() {
            snapshot.clean()?;
        }
        self.frame.revision = revision;
        Ok(())
    }
}
