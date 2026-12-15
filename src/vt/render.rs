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

pub struct Renderer {
    pub(crate) native: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    pub images: images::Images,
    pub frame: Frame,
}

impl Renderer {
    pub fn new() -> Result<Self> {
        Ok(Self {
            native: RenderState::new().map_err(|e| e.to_string())?,
            rows: RowIterator::new().map_err(|e| e.to_string())?,
            cells: CellIterator::new().map_err(|e| e.to_string())?,
            images: images::Images::new()?,
            frame: Frame {
                image_screen: 1,
                ..Frame::default()
            },
        })
    }

    pub fn set_overscan(&mut self, options: FrameOptions) -> Result<()> {
        let current = self.native.overscan_request().map_err(|e| e.to_string())?;
        if current.above != options.overscan_above || current.below != options.overscan_below {
            self.native
                .set_overscan(Overscan {
                    above: options.overscan_above,
                    below: options.overscan_below,
                })
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn update(
        &mut self,
        terminal: &Terminal<'static, 'static>,
        force: bool,
        screen_changed: bool,
        revision: u64,
        materialize: bool,
    ) -> Result<bool> {
        self.frame.synchronized_output = terminal
            .mode(libghostty_vt::mode::Mode::SYNC_OUTPUT)
            .map_err(|e| e.to_string())?;
        self.frame.mouse_shape = mouse_shape(terminal.mouse_shape().map_err(|e| e.to_string())?)?;
        let snapshot = self.native.update(terminal).map_err(|e| e.to_string())?;
        if force || screen_changed {
            snapshot.set_dirty(Dirty::Full).map_err(|e| e.to_string())?;
        }
        let columns = u32::from(snapshot.cols().map_err(|e| e.to_string())?);
        let rows = u32::from(snapshot.rows().map_err(|e| e.to_string())?);
        let dimensions_changed = columns != self.frame.columns || rows != self.frame.rows;
        let captured = snapshot.overscan().map_err(|e| e.to_string())?;
        let capture_changed = captured.above != self.frame.overscan_above
            || captured.below != self.frame.overscan_below;
        if capture_changed {
            snapshot.set_dirty(Dirty::Full).map_err(|e| e.to_string())?;
        }
        if dimensions_changed {
            snapshot.set_dirty(Dirty::Full).map_err(|e| e.to_string())?;
        }
        let dirty = snapshot.dirty().map_err(|e| e.to_string())? != Dirty::Clean;
        let images_changed = self.images.update(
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
        let colors = snapshot.colors().map_err(|e| e.to_string())?;
        self.frame.background = rgb(colors.background);
        // Native dirty flags accumulate until a frame client consumes the rows.
        if materialize {
            self.frame
                .lines
                .resize_with(rows as usize, FrameRow::default);
            self.frame.overscan_lines.resize_with(
                usize::from(captured.above) + usize::from(captured.below),
                FrameRow::default,
            );
            let mut rows_iter = self.rows.update(&snapshot).map_err(|e| e.to_string())?;
            while let Some((_, row)) = rows_iter.next_dirty() {
                let viewport_y = row.viewport_y().map_err(|e| e.to_string())?;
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
                line.index =
                    (viewport_y >= 0 && viewport_y < rows as i32).then_some(viewport_y as u32);
                line.viewport_y = viewport_y;
                line.id = Some(row.id().map_err(|e| e.to_string())?);
                line.revision = revision;
                line.wrapped = row
                    .raw_row()
                    .and_then(|r| r.is_wrapped())
                    .map_err(|e| e.to_string())?;
                line.cells.resize_with(columns as usize, FrameCell::default);
                let selection = row.selection().map_err(|e| e.to_string())?;
                let mut cells_iter = self.cells.update(row).map_err(|e| e.to_string())?;
                let mut column = 0usize;
                while let Some(cell) = cells_iter.next() {
                    if column >= columns as usize {
                        break;
                    }
                    let target = &mut line.cells[column];
                    target.width = match cell
                        .raw_cell()
                        .and_then(|c| c.wide())
                        .map_err(|e| e.to_string())?
                    {
                        CellWide::Narrow => 1,
                        CellWide::Wide => 2,
                        CellWide::SpacerTail | CellWide::SpacerHead => 0,
                    };
                    let style = cell.style().map_err(|e| e.to_string())?;
                    let mut fg = cell
                        .fg_color()
                        .map_err(|e| e.to_string())?
                        .unwrap_or(colors.foreground);
                    let mut bg = cell
                        .bg_color()
                        .map_err(|e| e.to_string())?
                        .unwrap_or(colors.background);
                    if style.inverse {
                        std::mem::swap(&mut fg, &mut bg);
                    }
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
                    cell.graphemes_utf8(&mut target.text)
                        .map_err(|e| e.to_string())?;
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
                    column += 1;
                }
            }
        }
        let cursor = snapshot.cursor().map_err(|e| e.to_string())?;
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
            color: snapshot.cursor_color().map_err(|e| e.to_string())?.map(rgb),
            password_input: cursor.password_input,
            wide_tail: cursor.viewport.is_some_and(|point| point.at_wide_tail),
        };
        if materialize {
            snapshot.clean().map_err(|e| e.to_string())?;
        }
        Ok(dirty || images_changed || dimensions_changed)
    }
}
