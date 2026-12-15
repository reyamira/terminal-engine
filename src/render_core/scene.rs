use super::{RenderOptions, SharedText, Source, TextResources, images::Layers};
use crate::{
    Cursor, Error, ErrorKind, Frame, FrameCell, FrameDeltaCursor, FrameIdentity, FrameRowDelta,
    Result,
};
use std::{mem::size_of, rc::Rc};

pub(crate) struct Rectangle {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub color: u32,
    pub opacity: u8,
}
pub(crate) struct Text {
    pub buffer: Rc<super::shaping::ShapedRun>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub color: u32,
}
#[derive(Default)]
pub(crate) struct Row {
    pub backgrounds: Vec<Rectangle>,
    pub decorations: Vec<Rectangle>,
    pub text: Vec<Text>,
    pub cursor: Option<Rectangle>,
}

#[derive(PartialEq, Eq)]
struct CursorState(u32, u32, bool, &'static str, Option<u32>, bool);
impl CursorState {
    fn from(cursor: &Cursor) -> Self {
        Self(
            cursor.column.saturating_sub(u32::from(cursor.wide_tail)),
            cursor.row,
            cursor.visible,
            cursor.style,
            cursor.color,
            cursor.wide_tail,
        )
    }
}

/// Cached viewport geometry. Backends add padding when they draw this scene.
pub(crate) struct Scene {
    pub resources: SharedText,
    pub options: RenderOptions,
    /// Padded output dimensions, validated before scene or backend allocations.
    pub width: u32,
    pub height: u32,
    pub rows: Vec<Row>,
    pub dirty: Vec<usize>,
    pub background: u32,
    pub layers: Layers,
    pub layers_changed: bool,
    cursor: Option<CursorState>,
    delta: FrameDeltaCursor,
    dirty_rows: Vec<bool>,
    initialized: bool,
    checked_input: Option<(FrameIdentity, u64)>,
    checked_bytes: usize,
}

impl Scene {
    pub fn new(resources: SharedText, options: RenderOptions) -> Self {
        Self {
            resources,
            options,
            width: 0,
            height: 0,
            rows: Vec::new(),
            dirty: Vec::new(),
            background: 0,
            layers: Layers::default(),
            layers_changed: false,
            cursor: None,
            delta: FrameDeltaCursor::default(),
            dirty_rows: Vec::new(),
            initialized: false,
            checked_input: None,
            checked_bytes: 0,
        }
    }

    /// Discard the baseline after a failed draw or loss of backend pixels.
    pub fn invalidate(&mut self) {
        self.initialized = false;
        self.delta.reset();
        self.checked_input = None;
    }

    pub fn update(&mut self, mut source: Source<'_>) -> Result<()> {
        let result = self.capture(&mut source);
        if result.is_err() {
            self.invalidate();
        }
        result
    }

    fn capture(&mut self, source: &mut Source<'_>) -> Result<()> {
        let identity = source.identity();
        let detached = identity.is_none();
        let (width, height, mut budget) = {
            let frame = source.frame()?;
            let (width, height) = self.options.dimensions(frame.columns, frame.rows)?;
            if detached && !frame.placements.is_empty() {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "captured frames have no image resources; render a session or view",
                ));
            }
            let key = identity.map(|identity| (identity, frame.revision));
            let bytes = if key.is_some() && key == self.checked_input {
                self.checked_bytes
            } else {
                let bytes = check_frame(frame, &self.options)?;
                self.checked_input = key;
                self.checked_bytes = bytes;
                bytes
            };
            (width, height, bytes)
        };
        let resized = self.width != width || self.height != height;
        self.width = width;
        self.height = height;
        self.layers_changed = self.layers.update(source, &self.options)?;
        let count;
        if let Some(delta) = source.delta(&mut self.delta)? {
            count = delta.metadata.rows as usize;
            self.dirty_rows.resize(count, false);
            self.dirty_rows.fill(false);
            let dirty = &mut self.dirty_rows;
            if !self.initialized
                || resized
                || delta.is_reset()
                || self.layers_changed
                || self.background != delta.metadata.background
            {
                dirty.fill(true);
            }
            let cursor = CursorState::from(delta.metadata.cursor);
            if self.options.show_cursor && self.cursor.as_ref() != Some(&cursor) {
                if let Some(previous) = &self.cursor {
                    if let Some(row) = dirty.get_mut(previous.1 as usize) {
                        *row = true;
                    }
                }
                if let Some(row) = dirty.get_mut(cursor.1 as usize) {
                    *row = true;
                }
            }
            for change in &delta.rows {
                let y = match change {
                    FrameRowDelta::Replace { row, .. } => row.viewport_y,
                    FrameRowDelta::Reuse { to_y, .. } => *to_y,
                };
                if y >= 0 {
                    if let Some(row) = dirty.get_mut(y as usize) {
                        *row = true;
                    }
                }
            }
            self.background = delta.metadata.background;
            self.cursor = Some(cursor);
        } else {
            let frame = source.frame()?;
            count = frame.rows as usize;
            self.dirty_rows.resize(count, true);
            self.dirty_rows.fill(true);
            self.background = frame.background;
            self.cursor = Some(CursorState::from(&frame.cursor));
        }
        self.rows.resize_with(count, Row::default);
        self.rows.truncate(count);
        self.dirty.clear();
        self.dirty.extend(
            self.dirty_rows
                .iter()
                .enumerate()
                .filter_map(|(y, dirty)| dirty.then_some(y)),
        );
        if !self.dirty.is_empty() {
            let frame = source.frame()?;
            let mut resources = self.resources.borrow_mut();
            // Native frames keep rows in viewport order. Captured frames may not.
            for &y in &self.dirty {
                let row = &mut self.rows[y];
                row.backgrounds.clear();
                row.decorations.clear();
                row.text.clear();
                row.cursor = None;
                if let Some(line) = frame
                    .lines
                    .get(y)
                    .filter(|line| line.viewport_y == y as i32)
                    .or_else(|| frame.lines.iter().find(|line| line.viewport_y == y as i32))
                {
                    build_row(
                        row,
                        &line.cells,
                        frame.columns,
                        y as u32,
                        frame.background,
                        &frame.cursor,
                        &mut resources,
                        &self.options,
                        &mut budget,
                    )?;
                }
            }
        }
        self.initialized = true;
        Ok(())
    }
}

/// Bound input traversal, row storage, and shaping work before allocation.
fn check_frame(frame: &Frame, options: &RenderOptions) -> Result<usize> {
    let mut bytes = 0usize;
    let mut add = |count: usize, size: usize| -> Result<()> {
        let extra = count.checked_mul(size).ok_or_else(super::options::limit)?;
        options.check_bytes(bytes, extra)?;
        bytes += extra;
        Ok(())
    };
    add(
        frame.rows as usize,
        size_of::<Row>() + size_of::<usize>() + 1,
    )?;
    add(frame.lines.len(), size_of::<crate::FrameRow>())?;
    add(frame.placements.len(), size_of::<crate::ImagePlacement>())?;
    for line in &frame.lines {
        add(line.cells.len(), size_of::<FrameCell>())?;
        if line.viewport_y < 0 || line.viewport_y as u32 >= frame.rows {
            continue;
        }
        for cell in line.cells.iter().take(frame.columns as usize) {
            // Each UTF-8 byte bounds a scalar, shaping anchors, and output glyphs.
            add(
                cell.text.len().max(1),
                size_of::<cosmic_text::LayoutGlyph>() * 4 + 64,
            )?;
        }
    }
    Ok(bytes)
}

fn push_rectangle(
    target: &mut Vec<Rectangle>,
    rectangle: Rectangle,
    options: &RenderOptions,
    bytes: &mut usize,
) -> Result<()> {
    options.check_bytes(*bytes, size_of::<Rectangle>())?;
    *bytes += size_of::<Rectangle>();
    target.push(rectangle);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_row(
    row: &mut Row,
    cells: &[FrameCell],
    columns: u32,
    y: u32,
    background: u32,
    cursor: &Cursor,
    resources: &mut TextResources,
    options: &RenderOptions,
    budget: &mut usize,
) -> Result<()> {
    let cw = options.cell_width as f32;
    let ch = options.cell_height as f32;
    let cy = y as f32 * ch;
    let cursor_column = cursor.column.saturating_sub(u32::from(cursor.wide_tail));
    let cursor_here =
        options.show_cursor && cursor.visible && cursor.row == y && cursor_column < columns;
    let block = cursor_here && !matches!(cursor.style, "bar" | "underline" | "hollow");
    let mut run = String::new();
    let mut anchors = Vec::new();
    let mut run_start = 0;
    let mut run_end = 0;
    let mut style = (false, false, 0);
    let flush = |row: &mut Row,
                 run: &mut String,
                 anchors: &mut Vec<(usize, usize)>,
                 start: usize,
                 end: usize,
                 style: (bool, bool, u32),
                 resources: &mut TextResources| {
        if !run.is_empty() && !run.trim().is_empty() {
            anchors.push((run.len(), end - start));
            row.text.push(Text {
                buffer: resources.shape(run, anchors, style.0, style.1),
                x: start as f32 * cw,
                y: cy,
                width: (end - start) as f32 * cw,
                color: style.2,
            });
        }
        run.clear();
        anchors.clear();
    };
    for (column, cell) in cells.iter().take(columns as usize).enumerate() {
        let x = column as f32 * cw;
        let span = u32::from(cell.width).min(columns - column as u32);
        let width = span as f32 * cw;
        if cell.selected || cell.bg != background {
            push_rectangle(
                &mut row.backgrounds,
                Rectangle {
                    x,
                    y: cy,
                    width: cw,
                    height: ch,
                    color: if cell.selected {
                        options.selection_background
                    } else {
                        cell.bg
                    },
                    opacity: 255,
                },
                options,
                budget,
            )?;
        }
        if cell.width == 0 {
            continue;
        }
        let color = if block && column as u32 == cursor_column {
            cell.bg
        } else if cell.selected {
            options.selection_foreground
        } else {
            cell.fg
        };
        let skip = cell.image_placeholder || cell.invisible;
        let mut geometry_error = None;
        let mut grid_metrics = resources.grid_metrics;
        grid_metrics.cell_width = span * options.cell_width;
        let grid = !skip
            && super::grid::rectangles(
                &cell.text,
                cell.underline,
                &grid_metrics,
                |dx, dy, w, h, underline, opacity| {
                    if geometry_error.is_none() {
                        geometry_error = push_rectangle(
                            &mut row.decorations,
                            Rectangle {
                                x: x + dx as f32,
                                y: cy + dy as f32,
                                width: w as f32,
                                height: h as f32,
                                color: if underline {
                                    cell.underline_color.unwrap_or(color)
                                } else {
                                    color
                                },
                                opacity,
                            },
                            options,
                            budget,
                        )
                        .err();
                    }
                },
            );
        if let Some(error) = geometry_error {
            return Err(error);
        }
        if !skip {
            if cell.strikethrough {
                push_rectangle(
                    &mut row.decorations,
                    Rectangle {
                        x,
                        y: cy + grid_metrics.strikethrough_position as f32,
                        width,
                        height: grid_metrics.strikethrough_thickness as f32,
                        color,
                        opacity: 255,
                    },
                    options,
                    budget,
                )?;
            }
            if cell.overline {
                push_rectangle(
                    &mut row.decorations,
                    Rectangle {
                        x,
                        y: cy + grid_metrics.overline_position as f32,
                        width,
                        height: grid_metrics.overline_thickness as f32,
                        color,
                        opacity: 255,
                    },
                    options,
                    budget,
                )?;
            }
        }
        let next_style = (cell.bold, cell.italic, color);
        if skip || grid || (!run.is_empty() && (next_style != style || column != run_end)) {
            flush(
                row,
                &mut run,
                &mut anchors,
                run_start,
                run_end,
                style,
                resources,
            );
        }
        if !skip && !grid {
            if run.is_empty() {
                run_start = column;
                style = next_style;
            }
            anchors.push((run.len(), column - run_start));
            run.push_str(if cell.text.is_empty() {
                " "
            } else {
                &cell.text
            });
            run_end = column + span as usize;
        }
    }
    flush(
        row,
        &mut run,
        &mut anchors,
        run_start,
        run_end,
        style,
        resources,
    );
    if cursor_here {
        let span = cells
            .get(cursor_column as usize)
            .map_or(1, |c| c.width.clamp(1, 2)) as u32;
        let x = cursor_column as f32 * cw;
        let width = span.min(columns - cursor_column) as f32 * cw;
        let color = cursor.color.unwrap_or(0xe0e6f0);
        let mut rect = |dx, dy, w, h| {
            push_rectangle(
                &mut row.decorations,
                Rectangle {
                    x: x + dx,
                    y: cy + dy,
                    width: w,
                    height: h,
                    color,
                    opacity: 255,
                },
                options,
                budget,
            )
        };
        match cursor.style {
            "bar" => rect(0.0, 0.0, 2.0f32.min(width), ch)?,
            "underline" => {
                let h = 2.0f32.min(ch);
                rect(0.0, ch - h, width, h)?;
            }
            "hollow" => {
                rect(0.0, 0.0, width, 1.0)?;
                rect(0.0, ch - 1.0, width, 1.0)?;
                rect(0.0, 0.0, 1.0, ch)?;
                rect(width - 1.0, 0.0, 1.0, ch)?;
            }
            _ => {
                row.cursor = Some(Rectangle {
                    x,
                    y: cy,
                    width,
                    height: ch,
                    color,
                    opacity: 255,
                })
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "scene_tests.rs"]
mod tests;
