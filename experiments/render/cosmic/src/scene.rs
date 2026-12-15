use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, Weight, Wrap};
use std::collections::HashMap;
use terminal_engine::{Frame, FrameCell};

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
    pub buffer: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub color: u32,
}

pub struct Scene {
    pub fonts: FontSystem,
    pub buffers: Vec<Buffer>,
    shapes: HashMap<(bool, bool), HashMap<String, usize>>,
    pub backgrounds: Vec<Rectangle>,
    pub decorations: Vec<Rectangle>,
    pub text: Vec<Text>,
}

impl Scene {
    pub fn new() -> Self {
        Self {
            fonts: FontSystem::new(),
            buffers: Vec::new(),
            shapes: HashMap::new(),
            backgrounds: Vec::new(),
            decorations: Vec::new(),
            text: Vec::new(),
        }
    }

    pub fn update(&mut self, frame: &Frame) {
        self.backgrounds.clear();
        self.decorations.clear();
        self.text.clear();
        let cursor = &frame.cursor;
        let cursor_column = if cursor.wide_tail {
            cursor.column.saturating_sub(1)
        } else {
            cursor.column
        };
        let cursor_visible =
            cursor.visible && cursor_column < frame.columns && cursor.row < frame.rows;
        for row in &frame.lines {
            if row.viewport_y < 0 || row.viewport_y >= frame.rows as i32 {
                continue;
            }
            let y = row.viewport_y as f32 * CELL_HEIGHT;
            for (column, cell) in row.cells.iter().take(frame.columns as usize).enumerate() {
                let x = column as f32 * CELL_WIDTH;
                if cell.bg == frame.background && !cell.selected {
                    continue;
                }
                self.backgrounds.push(Rectangle {
                    x,
                    y,
                    width: CELL_WIDTH,
                    height: CELL_HEIGHT,
                    color: if cell.selected { 0x364f73 } else { cell.bg },
                });
            }
        }
        if cursor_visible {
            let cell = frame
                .lines
                .iter()
                .find(|row| row.viewport_y == cursor.row as i32)
                .and_then(|row| row.cells.get(cursor_column as usize));
            let span = cell.map_or(1, |cell| cell.width.clamp(1, 2)) as f32;
            let x = cursor_column as f32 * CELL_WIDTH;
            let y = cursor.row as f32 * CELL_HEIGHT;
            let width =
                (span * CELL_WIDTH).min((frame.columns - cursor_column) as f32 * CELL_WIDTH);
            let color = cursor.color.unwrap_or(0xe0e6f0);
            match cursor.style {
                "bar" => self.decorations.push(Rectangle {
                    x,
                    y,
                    width: 2.0,
                    height: CELL_HEIGHT,
                    color,
                }),
                "underline" => self.decorations.push(Rectangle {
                    x,
                    y: y + 20.0,
                    width,
                    height: 2.0,
                    color,
                }),
                "hollow" => {
                    for (dx, dy, w, h) in [
                        (0.0, 0.0, width, 1.0),
                        (0.0, 21.0, width, 1.0),
                        (0.0, 0.0, 1.0, 22.0),
                        (width - 1.0, 0.0, 1.0, 22.0),
                    ] {
                        self.decorations.push(Rectangle {
                            x: x + dx,
                            y: y + dy,
                            width: w,
                            height: h,
                            color,
                        });
                    }
                }
                _ => self.backgrounds.push(Rectangle {
                    x,
                    y,
                    width,
                    height: CELL_HEIGHT,
                    color,
                }),
            }
        }
        for row in &frame.lines {
            if row.viewport_y < 0 || row.viewport_y >= frame.rows as i32 {
                continue;
            }
            for (column, cell) in row.cells.iter().take(frame.columns as usize).enumerate() {
                if cell.width == 0 || cell.image_placeholder || cell.invisible {
                    continue;
                }
                let x = column as f32 * CELL_WIDTH;
                let y = row.viewport_y as f32 * CELL_HEIGHT;
                let width =
                    u32::from(cell.width).min(frame.columns - column as u32) as f32 * CELL_WIDTH;
                let block_cursor = cursor_visible
                    && cursor.row as i32 == row.viewport_y
                    && cursor_column as usize == column
                    && !matches!(cursor.style, "bar" | "underline" | "hollow");
                let color = if block_cursor {
                    cell.bg
                } else if cell.selected {
                    0xf4f7ff
                } else {
                    cell.fg
                };
                if !cell.text.trim().is_empty() {
                    let shapes = self.shapes.entry((cell.bold, cell.italic)).or_default();
                    let index = if let Some(index) = shapes.get(cell.text.as_str()) {
                        *index
                    } else {
                        let mut buffer =
                            Buffer::new(&mut self.fonts, Metrics::new(16.0, CELL_HEIGHT));
                        buffer.set_size(Some(4096.0), Some(CELL_HEIGHT));
                        buffer.set_wrap(Wrap::None);
                        buffer.set_text(
                            &cell.text,
                            &Attrs::new()
                                .family(Family::Name("DejaVu Sans Mono"))
                                .weight(if cell.bold {
                                    Weight::BOLD
                                } else {
                                    Weight::NORMAL
                                })
                                .style(if cell.italic {
                                    Style::Italic
                                } else {
                                    Style::Normal
                                }),
                            Shaping::Advanced,
                            None,
                        );
                        buffer.shape_until_scroll(&mut self.fonts, false);
                        let index = self.buffers.len();
                        self.buffers.push(buffer);
                        shapes.insert(cell.text.clone(), index);
                        index
                    };
                    self.text.push(Text {
                        buffer: index,
                        x,
                        y,
                        width,
                        color,
                    });
                }
                self.decorate(cell, x, y, width, color);
            }
        }
    }

    fn decorate(&mut self, cell: &FrameCell, x: f32, y: f32, width: f32, color: u32) {
        let mut line = |dx, dy, w, h, c| {
            self.decorations.push(Rectangle {
                x: x + dx,
                y: y + dy,
                width: w,
                height: h,
                color: c,
            })
        };
        let underline = cell.underline_color.unwrap_or(color);
        match cell.underline {
            "" | "none" => {}
            "double" => {
                line(0.0, 18.0, width, 1.0, underline);
                line(0.0, 20.0, width, 1.0, underline);
            }
            "dotted" | "dashed" => {
                let dash: f32 = if cell.underline == "dotted" { 1.0 } else { 3.0 };
                let mut dx = 0.0;
                while dx < width {
                    line(dx, 19.0, dash.min(width - dx), 1.0, underline);
                    dx += dash + 2.0;
                }
            }
            "curly" => {
                let mut dx = 0.0;
                while dx < width {
                    line(
                        dx,
                        18.0 + (dx as i32 % 4 - 2).abs() as f32,
                        1.0,
                        1.0,
                        underline,
                    );
                    dx += 1.0;
                }
            }
            _ => line(0.0, 19.0, width, 1.0, underline),
        }
        if cell.strikethrough {
            line(0.0, 10.0, width, 1.0, color);
        }
        if cell.overline {
            line(0.0, 1.0, width, 1.0, color);
        }
    }
}

pub fn baseline_offset(buffer: &Buffer) -> f32 {
    // Glyphon rounds the layout baseline before adding the physical glyph offset.
    16.0 - buffer
        .layout_runs()
        .next()
        .map_or(16.0, |run| run.line_y.round())
}

pub fn rgb(color: u32) -> cosmic_text::Color {
    cosmic_text::Color::rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}
