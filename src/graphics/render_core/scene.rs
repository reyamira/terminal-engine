use super::{
    CursorRenderState, background::BackgroundLayer, cursor::CursorPolicy,
    hyperlink::HyperlinkHover, ime::ImeState, search::SearchHighlights, sync::SynchronizedOutput,
};
use super::{RenderOptions, SharedText, Source, SourceIdentity, TextResources, images::Layers};
use crate::{Cursor, Error, ErrorKind, Frame, FrameCell, FrameDeltaCursor, FrameRowDelta, Result};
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
    pub opacity: u8,
    pub background_luminance: f32,
}
#[derive(Default)]
pub(crate) struct Row {
    pub backgrounds: Vec<Rectangle>,
    pub underlines: Vec<Rectangle>,
    /// Box, block and other glyphs that the renderer draws as geometry.
    pub glyphs: Vec<Rectangle>,
    pub decorations: Vec<Rectangle>,
    pub text: Vec<Text>,
    pub cursor: Option<Rectangle>,
    /// A cursor shape that is a font glyph. It paints over the row's text.
    pub cursor_text: Option<Text>,
    /// Text of the drawn font runs without blank cells, while a host needs it.
    #[cfg(all(feature = "render-gpu", any(target_arch = "wasm32", test)))]
    pub font_text: Option<String>,
}

impl Row {
    /// Every font glyph run, in paint order.
    pub fn texts(&self) -> impl Iterator<Item = &Text> {
        self.text.iter().chain(&self.cursor_text)
    }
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
    pub(crate) background_layer: BackgroundLayer,
    pub(crate) cursor_policy: CursorPolicy,
    pub(crate) ime: ImeState,
    pub(crate) sync: SynchronizedOutput,
    pub(crate) hyperlink: HyperlinkHover,
    search: SearchHighlights,
    #[cfg(feature = "render-gpu")]
    pub(crate) cell_regions: super::cell_regions::CellRegions,
    /// Fill [`Row::font_text`] in every row that an update rebuilds.
    #[cfg(all(feature = "render-gpu", any(target_arch = "wasm32", test)))]
    pub(crate) track_font_text: bool,
    pub layers_changed: bool,
    cursor: Option<CursorState>,
    delta: FrameDeltaCursor,
    dirty_rows: Vec<bool>,
    initialized: bool,
    checked_input: Option<(SourceIdentity, u64)>,
    rendered_input: Option<SourceIdentity>,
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
            background_layer: Default::default(),
            cursor_policy: Default::default(),
            ime: Default::default(),
            sync: Default::default(),
            hyperlink: Default::default(),
            search: Default::default(),
            #[cfg(feature = "render-gpu")]
            cell_regions: Default::default(),
            #[cfg(all(feature = "render-gpu", any(target_arch = "wasm32", test)))]
            track_font_text: false,
            layers_changed: false,
            cursor: None,
            delta: FrameDeltaCursor::default(),
            dirty_rows: Vec::new(),
            initialized: false,
            checked_input: None,
            rendered_input: None,
            checked_bytes: 0,
        }
    }

    /// Discard the baseline after a failed draw or loss of backend pixels.
    pub fn invalidate(&mut self) {
        self.initialized = false;
        self.delta.reset();
        self.checked_input = None;
    }

    pub fn hold(&mut self, source: &mut Source<'_>) -> Result<bool> {
        if self.sync.update(source)? {
            self.dirty.clear();
            self.layers_changed = false;
            return Ok(true);
        }
        if self.sync.take_released() {
            self.invalidate();
        }
        Ok(false)
    }

    pub fn next_deadline(&self) -> Option<web_time::Instant> {
        self.sync
            .next_deadline()
            .or_else(|| self.cursor_policy.next_deadline())
    }

    #[cfg(any(feature = "render-cpu", test))]
    pub fn update(&mut self, mut source: Source<'_>) -> Result<()> {
        self.update_layers(&mut source, None)
    }

    pub fn update_layers(
        &mut self,
        source: &mut Source<'_>,
        gpu_changed: Option<bool>,
    ) -> Result<()> {
        let result = self.capture(source, gpu_changed);
        if result.is_err() {
            self.invalidate();
        }
        result
    }

    fn capture(&mut self, source: &mut Source<'_>, gpu_changed: Option<bool>) -> Result<()> {
        let identity = source.cache_identity();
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
        self.ime.check_bytes(&self.options, &mut budget)?;
        let resized = self.width != width || self.height != height;
        self.width = width;
        self.height = height;
        let search_changed = self.search.update(source)?;
        let activity = source.cursor_activity();
        let frame = source.frame()?;
        let count = frame.rows as usize;
        self.dirty_rows.resize(count, false);
        self.dirty_rows.fill(false);
        self.ime
            .update(frame, &mut self.dirty_rows, &self.options)?;
        let padding = self.options.padding * 2;
        self.background_layer.update(
            self.options.background_image.as_ref(),
            width - padding,
            height - padding,
            frame.background,
            self.options.appearance.background_opacity as f32,
            &self.options,
        )?;
        let cursor_changed = self.cursor_policy.update(
            &frame.cursor,
            self.ime.active(),
            activity,
            web_time::Instant::now(),
            self.options.show_cursor
                && frame.cursor.row < frame.rows
                && frame.cursor.column < frame.columns,
        );
        self.layers_changed = match gpu_changed {
            Some(changed) => changed,
            None => self.layers.update_with_context(
                source,
                &self.options,
                self.background_layer.pixels.as_ref(),
                self.background_layer.generation,
                &self.search,
                &self.ime,
            )?,
        };
        if let Some(delta) = source.delta(&mut self.delta)? {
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
            if self.options.show_cursor && (cursor_changed || self.cursor.as_ref() != Some(&cursor))
            {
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
            if !self.initialized
                || resized
                || self.layers_changed
                || identity.is_none()
                || self.rendered_input != identity
                || cursor_changed
            {
                self.dirty_rows.fill(true);
            }
            self.background = frame.background;
            self.cursor = Some(CursorState::from(&frame.cursor));
        }
        self.hyperlink
            .update(source, &mut self.dirty_rows, &self.options, &mut budget)?;
        #[cfg(feature = "render-gpu")]
        self.cell_regions.update(source, &mut self.dirty_rows)?;
        if search_changed {
            self.search.mark_dirty(&mut self.dirty_rows);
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
                row.underlines.clear();
                row.glyphs.clear();
                row.decorations.clear();
                row.text.clear();
                row.cursor = None;
                row.cursor_text = None;
                #[cfg(all(feature = "render-gpu", any(target_arch = "wasm32", test)))]
                if self.track_font_text {
                    row.font_text.get_or_insert_default().clear();
                }
                let cells = frame
                    .lines
                    .get(y)
                    .filter(|line| line.viewport_y == y as i32)
                    .or_else(|| frame.lines.iter().find(|line| line.viewport_y == y as i32))
                    .map_or(&[][..], |line| line.cells.as_slice());
                build_row(
                    row,
                    cells,
                    frame.columns,
                    y as u32,
                    frame.background,
                    &frame.cursor,
                    self.cursor_policy.render_state(),
                    &self.ime,
                    &self.search,
                    &self.hyperlink,
                    #[cfg(feature = "render-gpu")]
                    &self.cell_regions,
                    #[cfg(feature = "render-gpu")]
                    frame.foreground,
                    &mut resources,
                    &self.options,
                    &mut budget,
                )?;
            }
        }
        self.initialized = true;
        self.rendered_input = identity;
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
    super::ime::check_preedit(&frame.preedit, options, &mut bytes)?;
    Ok(bytes)
}

pub(crate) fn push_rectangle(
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
    cursor_state: CursorRenderState,
    ime: &ImeState,
    search: &SearchHighlights,
    hyperlink: &HyperlinkHover,
    #[cfg(feature = "render-gpu")] regions: &super::cell_regions::CellRegions,
    #[cfg(feature = "render-gpu")] foreground: u32,
    resources: &mut TextResources,
    options: &RenderOptions,
    budget: &mut usize,
) -> Result<()> {
    let cw = options.cell_width as f32;
    let ch = options.cell_height as f32;
    let cy = y as f32 * ch;
    let cursor_column = cursor.column.saturating_sub(u32::from(cursor.wide_tail));
    let cursor_here = options.show_cursor
        && cursor_state.shape.is_some()
        && cursor.row == y
        && cursor_column < columns;
    let block = cursor_here && cursor_state.is_block();
    let (cursor_fill, cursor_text) = cursor_state.colors(
        cursor,
        cells.get(cursor_column as usize),
        background,
        options,
    );
    let mut run = String::new();
    let mut anchors = Vec::new();
    let mut run_start = 0;
    let mut run_end = 0;
    let mut style = (false, false, 0, 255, 0.0);
    let flush = |row: &mut Row,
                 run: &mut String,
                 anchors: &mut Vec<(usize, usize)>,
                 start: usize,
                 end: usize,
                 style: (bool, bool, u32, u8, f32),
                 resources: &mut TextResources| {
        if !run.is_empty() && !run.trim().is_empty() {
            anchors.push((run.len(), end - start));
            #[cfg(all(feature = "render-gpu", any(target_arch = "wasm32", test)))]
            if let Some(text) = &mut row.font_text {
                // Frames store cells that were never written as spaces too.
                let cells = anchors.windows(2).map(|pair| &run[pair[0].0..pair[1].0]);
                text.extend(cells.filter(|cell| *cell != " "));
            }
            row.text.push(Text {
                buffer: resources.shape(run, anchors, style.0, style.1),
                x: start as f32 * cw,
                y: cy,
                width: (end - start) as f32 * cw,
                color: style.2,
                opacity: style.3,
                background_luminance: style.4,
            });
        }
        run.clear();
        anchors.clear();
    };
    for (column, cell) in ime.cells(cells, columns, y) {
        let x = column as f32 * cw;
        let span = u32::from(cell.width).min(columns - column as u32);
        let span = ime.clip_span(column as u32, span, y);
        let composing = ime.covers(column as u32, y);
        let highlight = if composing {
            None
        } else {
            search.at(column as u32, y)
        };
        let (fg, bg, fg_alpha, bg_alpha) = options.cell_colors(cell, highlight, background);
        let text = cell.text.as_str();
        // Selection, search and preedit show the underlying text, not an animated substitute.
        #[cfg(feature = "render-gpu")]
        let ink = if cell.selected || highlight.is_some() || composing {
            None
        } else {
            regions.at(column, y)
        };
        #[cfg(feature = "render-gpu")]
        let (text, fg, fg_alpha) = if let Some(ink) = &ink {
            let (color, alpha) = options.appearance.contrasted_color(
                ink.foreground.unwrap_or(foreground),
                fg_alpha,
                bg,
                bg_alpha,
                background,
            );
            (ink.text(), color, alpha)
        } else {
            (text, fg, fg_alpha)
        };
        let bg_luminance = options
            .appearance
            .background_luminance(bg, bg_alpha, background);
        let width = span as f32 * cw;
        if bg_alpha != 0 {
            push_rectangle(
                &mut row.backgrounds,
                Rectangle {
                    x,
                    y: cy,
                    width: cw,
                    height: ch,
                    color: bg,
                    opacity: bg_alpha,
                },
                options,
                budget,
            )?;
        }
        if cell.width == 0 {
            continue;
        }
        let (color, opacity) = if block && column as u32 == cursor_column {
            (cursor_text, 255)
        } else {
            (fg, fg_alpha)
        };
        let skip = cell.image_placeholder || cell.invisible;
        let mut geometry_error = None;
        let mut grid_metrics = resources.grid_metrics;
        grid_metrics.cell_width = span * options.cell_width;
        let hovered = !composing && hyperlink.contains(column as u32, y, span);
        let hover_underline = hovered
            && !matches!(
                cell.underline,
                "single" | "double" | "curly" | "dotted" | "dashed"
            );
        let grid = !skip
            && super::grid::rectangles(
                text,
                if hover_underline {
                    "single"
                } else {
                    cell.underline
                },
                &grid_metrics,
                |dx, dy, w, h, underline, coverage| {
                    let (color, opacity) = if underline {
                        options.decoration_color(
                            cell,
                            highlight,
                            background,
                            if hover_underline {
                                None
                            } else {
                                cell.underline_color
                            },
                        )
                    } else {
                        (color, opacity)
                    };
                    if geometry_error.is_none() {
                        geometry_error = push_rectangle(
                            if underline {
                                &mut row.underlines
                            } else {
                                &mut row.glyphs
                            },
                            Rectangle {
                                x: x + dx as f32,
                                y: cy + dy as f32,
                                width: w as f32,
                                height: h as f32,
                                color,
                                opacity: (super::appearance::corrected_coverage(
                                    f32::from(coverage) / 255.0,
                                    super::appearance::luminance(color) * f32::from(opacity)
                                        / 255.0,
                                    bg_luminance,
                                ) * f32::from(opacity))
                                .round() as u8,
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
            let (color, opacity) = if cell.strikethrough || cell.overline {
                options.decoration_color(cell, highlight, background, None)
            } else {
                (color, opacity)
            };
            if cell.strikethrough {
                push_rectangle(
                    &mut row.decorations,
                    Rectangle {
                        x,
                        y: cy + grid_metrics.strikethrough_position as f32,
                        width,
                        height: grid_metrics.strikethrough_thickness as f32,
                        color,
                        opacity,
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
                        opacity,
                    },
                    options,
                    budget,
                )?;
            }
        }
        let next_style = (cell.bold, cell.italic, color, opacity, bg_luminance);
        if skip
            || grid
            || (!run.is_empty()
                && (next_style != style || column != run_end || ime.break_run(column as u32, y)))
        {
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
            run.push_str(if text.is_empty() { " " } else { text });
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
    ime.paint_caret(row, y, options, budget)?;
    if cursor_here {
        let span = cells
            .get(cursor_column as usize)
            .map_or(1, |c| c.width.clamp(1, 2)) as u32;
        let x = cursor_column as f32 * cw;
        let width = span.min(columns - cursor_column) * options.cell_width;
        let bg_luminance = cells.get(cursor_column as usize).map_or_else(
            || {
                options
                    .appearance
                    .background_luminance(background, 0, background)
            },
            |cell| {
                let (_, bg, _, alpha) =
                    options.cell_colors(cell, search.at(cursor_column, y), background);
                options
                    .appearance
                    .background_luminance(bg, alpha, background)
            },
        );
        cursor_state.paint(
            row,
            x,
            cy,
            width,
            cursor_fill,
            bg_luminance,
            resources,
            options,
            budget,
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "scene_tests.rs"]
mod tests;
