pub use crate::shaping::{SharedText, TextResources};
use render_common::{Result, images::Layers};
use terminal_engine::{Cursor, FrameCell, FrameDeltaCursor, FrameRowDelta, View};

pub const CELL_WIDTH: f32 = 10.0;
pub const CELL_HEIGHT: f32 = 22.0;

pub struct Rectangle {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub color: u32,
}
pub struct Text {
    pub buffer: std::rc::Rc<crate::shaping::ShapedRun>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub color: u32,
}
#[derive(Default)]
pub struct Row {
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
pub struct Scene {
    pub resources: SharedText,
    pub rows: Vec<Row>,
    pub dirty: Vec<usize>,
    pub background: u32,
    pub layers: Layers,
    pub layers_changed: bool,
    cursor: Option<CursorState>,
    delta: FrameDeltaCursor,
    dirty_rows: Vec<bool>,
    initialized: bool,
}
impl Scene {
    pub fn new(resources: SharedText) -> Self {
        Self {
            resources,
            rows: Vec::new(),
            dirty: Vec::new(),
            background: 0,
            layers: Layers::default(),
            layers_changed: false,
            cursor: None,
            delta: FrameDeltaCursor::default(),
            dirty_rows: Vec::new(),
            initialized: false,
        }
    }
    pub fn update(&mut self, view: &mut View) -> Result<()> {
        let images_changed = self
            .layers
            .update(view, CELL_WIDTH as u32, CELL_HEIGHT as u32)?;
        self.layers_changed = images_changed;
        let delta = view.frame_delta(&mut self.delta)?;
        let count = delta.metadata.rows as usize;
        self.dirty_rows.resize(count, false);
        self.dirty_rows.fill(false);
        let dirty = &mut self.dirty_rows;
        if !self.initialized
            || delta.is_reset()
            || images_changed
            || self.background != delta.metadata.background
        {
            dirty.fill(true);
        }
        let cursor = CursorState::from(delta.metadata.cursor);
        if self.cursor.as_ref() != Some(&cursor) {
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
        self.initialized = true;
        self.rows.resize_with(count, Row::default);
        self.rows.truncate(count);
        self.dirty.clear();
        self.dirty.extend(
            dirty
                .iter()
                .enumerate()
                .filter_map(|(y, dirty)| dirty.then_some(y)),
        );
        if self.dirty.is_empty() {
            return Ok(());
        }
        let frame = view.frame()?;
        let mut resources = self.resources.borrow_mut();
        for &y in &self.dirty {
            let row = &mut self.rows[y];
            row.backgrounds.clear();
            row.decorations.clear();
            row.text.clear();
            row.cursor = None;
            if let Some(line) = frame.lines.iter().find(|row| row.viewport_y == y as i32) {
                build_row(
                    row,
                    &line.cells,
                    frame.columns,
                    y as u32,
                    frame.background,
                    &frame.cursor,
                    &mut resources,
                );
            }
        }
        Ok(())
    }
}

fn build_row(
    row: &mut Row,
    cells: &[FrameCell],
    columns: u32,
    y: u32,
    background: u32,
    cursor: &Cursor,
    resources: &mut TextResources,
) {
    let cy = y as f32 * CELL_HEIGHT;
    let cursor_column = cursor.column.saturating_sub(u32::from(cursor.wide_tail));
    let cursor_here = cursor.visible && cursor.row == y && cursor_column < columns;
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
                x: start as f32 * CELL_WIDTH,
                y: cy,
                width: (end - start) as f32 * CELL_WIDTH,
                color: style.2,
            });
        }
        run.clear();
        anchors.clear();
    };
    for (column, cell) in cells.iter().take(columns as usize).enumerate() {
        let x = column as f32 * CELL_WIDTH;
        let width = u32::from(cell.width).min(columns - column as u32) as f32 * CELL_WIDTH;
        if cell.selected || cell.bg != background {
            row.backgrounds.push(Rectangle {
                x,
                y: cy,
                width: CELL_WIDTH,
                height: CELL_HEIGHT,
                color: if cell.selected { 0x364f73 } else { cell.bg },
            });
        }
        if cell.width == 0 {
            continue;
        }
        let color = if block && column as u32 == cursor_column {
            cell.bg
        } else if cell.selected {
            0xf4f7ff
        } else {
            cell.fg
        };
        let skip = cell.image_placeholder || cell.invisible;
        let grid = if skip {
            false
        } else {
            render_common::grid::rectangles(
                &cell.text,
                cell.underline,
                width as u32,
                CELL_HEIGHT as u32,
                16,
                |dx, dy, w, h, underline| {
                    row.decorations.push(Rectangle {
                        x: x + dx as f32,
                        y: cy + dy as f32,
                        width: w as f32,
                        height: h as f32,
                        color: if underline {
                            cell.underline_color.unwrap_or(color)
                        } else {
                            color
                        },
                    });
                },
            )
        };
        if !skip {
            if cell.strikethrough {
                row.decorations.push(Rectangle {
                    x,
                    y: cy + 10.0,
                    width,
                    height: 1.0,
                    color,
                });
            }
            if cell.overline {
                row.decorations.push(Rectangle {
                    x,
                    y: cy + 1.0,
                    width,
                    height: 1.0,
                    color,
                });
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
            run_end = column + cell.width as usize;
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
        let x = cursor_column as f32 * CELL_WIDTH;
        let width = span.min(columns - cursor_column) as f32 * CELL_WIDTH;
        let color = cursor.color.unwrap_or(0xe0e6f0);
        let mut rect = |dx, dy, w, h| {
            row.decorations.push(Rectangle {
                x: x + dx,
                y: cy + dy,
                width: w,
                height: h,
                color,
            })
        };
        match cursor.style {
            "bar" => rect(0.0, 0.0, 2.0, CELL_HEIGHT),
            "underline" => rect(0.0, 20.0, width, 2.0),
            "hollow" => {
                rect(0.0, 0.0, width, 1.0);
                rect(0.0, 21.0, width, 1.0);
                rect(0.0, 0.0, 1.0, CELL_HEIGHT);
                rect(width - 1.0, 0.0, 1.0, CELL_HEIGHT);
            }
            _ => {
                row.cursor = Some(Rectangle {
                    x,
                    y: cy,
                    width,
                    height: CELL_HEIGHT,
                    color,
                })
            }
        }
    }
}
pub fn rgb(color: u32) -> cosmic_text::Color {
    cosmic_text::Color::rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}
