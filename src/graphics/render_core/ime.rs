//! Shared composition layout and renderer-local rich IME overlays.

use super::{
    RenderOptions,
    scene::{Rectangle, Row, Scene, push_rectangle},
};
use crate::{Frame, FrameCell, Result};
use std::mem::size_of;
use unicode_segmentation::UnicodeSegmentation;

mod composition;
use composition::cluster_width;
pub use composition::{ImeAttribute, ImeComposition, ImeStyle, ImeUnderline};

/// Candidate-window anchor in physical, top-left output pixels, including padding.
/// Rich composition uses the visible caret cell; plain text uses its final cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImeRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Input {
    columns: u32,
    rows: u32,
    column: u32,
    row: u32,
    foreground: u32,
    background: u32,
}

#[derive(Clone, Copy)]
struct Range {
    start: u32,
    end: u32,
    row: u32,
}

#[derive(Default)]
pub(crate) struct ImeState {
    input: Option<Input>,
    preedit: String,
    composition: Option<ImeComposition>,
    changed: bool,
    range: Option<Range>,
    caret: Option<u32>,
    cells: Vec<FrameCell>,
}

/// Charge composition storage and shaping before copying or shaping input.
pub(crate) fn check_preedit(
    preedit: &str,
    options: &RenderOptions,
    bytes: &mut usize,
) -> Result<()> {
    // Each byte bounds one scalar, two terminal cells, and its shaping output.
    let extra = preedit
        .len()
        .checked_mul(size_of::<cosmic_text::LayoutGlyph>() * 4 + size_of::<FrameCell>() * 2 + 65)
        .ok_or_else(super::options::limit)?;
    options.check_bytes(*bytes, extra)?;
    *bytes += extra;
    Ok(())
}

impl ImeState {
    fn set_composition(
        &mut self,
        composition: Option<ImeComposition>,
        options: &RenderOptions,
    ) -> Result<()> {
        if let Some(composition) = &composition {
            composition.validate(options)?;
        }
        if self.composition != composition {
            self.composition = composition;
            self.changed = true;
        }
        Ok(())
    }

    fn cancel_composition(&mut self) {
        let canceled = Some(ImeComposition::default());
        if self.composition != canceled {
            self.composition = canceled;
            self.changed = true;
        }
    }

    pub(crate) fn check_bytes(&self, options: &RenderOptions, bytes: &mut usize) -> Result<()> {
        if let Some(composition) = &self.composition {
            composition.check_bytes(options, bytes)?;
        }
        Ok(())
    }

    pub(crate) fn update(
        &mut self,
        frame: &Frame,
        dirty: &mut [bool],
        options: &RenderOptions,
    ) -> Result<()> {
        let input = Input {
            columns: frame.columns,
            rows: frame.rows,
            column: frame
                .cursor
                .column
                .saturating_sub(u32::from(frame.cursor.wide_tail)),
            row: frame.cursor.row,
            foreground: frame.foreground,
            background: frame.background,
        };
        if self.input == Some(input)
            && !self.changed
            && (self.composition.is_some() || self.preedit == frame.preedit)
        {
            return Ok(());
        }
        // Metadata-only input must not depend on row/revision caches.
        if let Some(composition) = &self.composition {
            composition.check_bytes(options, &mut 0)?;
        } else {
            check_preedit(&frame.preedit, options, &mut 0)?;
            if self.preedit != frame.preedit {
                self.preedit.clear();
                self.preedit.push_str(&frame.preedit);
            }
        }
        let previous = self.range;
        self.input = Some(input);
        self.changed = false;
        self.range = None;
        self.caret = None;
        self.cells.clear();
        let text = self
            .composition
            .as_ref()
            .map_or(self.preedit.as_str(), |c| c.text.as_str());
        if input.column < input.columns && input.row < input.rows {
            let available = input.columns - input.column;
            let mut offset = 0;
            let mut width = 0u32;
            if let Some(composition) = &self.composition {
                let focus = composition.caret.unwrap_or(text.len());
                let (total, caret_column) = text.grapheme_indices(true).fold(
                    (0u32, 0u32),
                    |(total, caret), (byte, cluster)| {
                        let span = u32::from(cluster_width(cluster));
                        (
                            total.saturating_add(span),
                            caret.saturating_add(if byte < focus { span } else { 0 }),
                        )
                    },
                );
                let left = if total > input.columns {
                    caret_column.saturating_sub(
                        input
                            .columns
                            .saturating_sub(u32::from(composition.caret.is_some())),
                    )
                } else {
                    0
                };
                let mut column = 0u32;
                for (byte, cluster) in text.grapheme_indices(true) {
                    if column >= left {
                        offset = byte;
                        break;
                    }
                    column += u32::from(cluster_width(cluster));
                    offset = byte + cluster.len();
                }
                for cluster in text[offset..].graphemes(true) {
                    let span = u32::from(cluster_width(cluster));
                    if width + span > input.columns && width != 0 {
                        break;
                    }
                    width += span;
                }
            } else {
                // Preserve the native suffix policy, without dropping marks or
                // splitting an extended grapheme at the left clipping boundary.
                offset = text.len();
                for (byte, cluster) in text.grapheme_indices(true).rev() {
                    let span = u32::from(cluster_width(cluster));
                    if span == 0 {
                        continue;
                    }
                    width = width.saturating_add(span);
                    offset = byte;
                    if width > available {
                        break;
                    }
                }
            }
            if width > 0 {
                let start = input.column.saturating_sub(width.saturating_sub(available));
                let end = start.saturating_add(width).min(input.columns);
                self.range = Some(Range {
                    start,
                    end,
                    row: input.row,
                });
                let mut attribute = 0;
                for (relative, cluster) in text[offset..].grapheme_indices(true) {
                    let byte = offset + relative;
                    let span = cluster_width(cluster);
                    if span == 0 {
                        continue;
                    }
                    let column = start + self.cells.len() as u32;
                    if column >= end {
                        break;
                    }
                    let mut style = ImeStyle::default();
                    let mut selected = false;
                    if let Some(composition) = &self.composition {
                        while composition
                            .attributes
                            .get(attribute)
                            .is_some_and(|attr| attr.range.end <= byte)
                        {
                            attribute += 1;
                        }
                        if let Some(attr) = composition
                            .attributes
                            .get(attribute)
                            .filter(|attr| attr.range.contains(&byte))
                        {
                            style = attr.style;
                        }
                        selected = composition
                            .selection
                            .as_ref()
                            .is_some_and(|range| range.contains(&byte));
                        if composition.caret == Some(byte) {
                            self.caret = Some(column);
                        }
                    }
                    self.cells.push(FrameCell {
                        text: cluster.to_owned(),
                        width: span,
                        fg: style.foreground.unwrap_or(input.foreground),
                        bg: style.background.unwrap_or(input.background),
                        background_explicit: style.background.is_some(),
                        underline: style.underline.name(),
                        underline_color: style.underline_color,
                        bold: style.bold,
                        italic: style.italic,
                        strikethrough: style.strikethrough,
                        overline: style.overline,
                        selected,
                        ..Default::default()
                    });
                    for _ in 1..u32::from(span).min(end - column) {
                        self.cells.push(FrameCell {
                            fg: style.foreground.unwrap_or(input.foreground),
                            bg: style.background.unwrap_or(input.background),
                            background_explicit: style.background.is_some(),
                            selected,
                            ..Default::default()
                        });
                    }
                    if self.composition.as_ref().and_then(|c| c.caret) == Some(byte + cluster.len())
                    {
                        self.caret = Some((column + u32::from(span)).min(end));
                    }
                }
            }
        }
        // Preedit is metadata, not terminal output. It must dirty both the old
        // and new rows even if the terminal supplied no changed cells.
        for range in [previous, self.range].into_iter().flatten() {
            if let Some(row) = dirty.get_mut(range.row as usize) {
                *row = true;
            }
        }
        Ok(())
    }

    pub(crate) fn active(&self) -> bool {
        self.range.is_some()
            || self
                .composition
                .as_ref()
                .is_some_and(|c| !c.text.is_empty())
    }

    pub(crate) fn covers(&self, column: u32, y: u32) -> bool {
        self.range
            .is_some_and(|range| range.row == y && column >= range.start && column < range.end)
    }

    /// Borrow terminal cells outside composition and generated cells inside it.
    /// Missing terminal cells do not prevent composition from being displayed.
    pub(crate) fn cells<'a>(
        &'a self,
        cells: &'a [FrameCell],
        columns: u32,
        y: u32,
    ) -> impl Iterator<Item = (usize, &'a FrameCell)> {
        let range = self.range.filter(|range| range.row == y);
        let count = cells
            .len()
            .max(range.map_or(0, |range| range.end as usize))
            .min(columns as usize);
        (0..count).filter_map(move |column| {
            let cell = if let Some(range) =
                range.filter(|range| column >= range.start as usize && column < range.end as usize)
            {
                self.cells.get(column - range.start as usize)
            } else {
                cells.get(column)
            };
            cell.map(|cell| (column, cell))
        })
    }

    /// A terminal wide glyph must not extend into the composition overlay.
    pub(crate) fn clip_span(&self, column: u32, span: u32, y: u32) -> u32 {
        if let Some(range) = self
            .range
            .filter(|range| range.row == y && column < range.start)
        {
            span.min(range.start - column)
        } else {
            span
        }
    }

    /// Composition must not join or form ligatures with terminal text.
    pub(crate) fn break_run(&self, column: u32, y: u32) -> bool {
        self.range
            .is_some_and(|range| range.row == y && (column == range.start || column == range.end))
    }

    pub(crate) fn paint_caret(
        &self,
        row: &mut Row,
        y: u32,
        options: &RenderOptions,
        budget: &mut usize,
    ) -> Result<()> {
        let Some(range) = self.range.filter(|range| range.row == y) else {
            return Ok(());
        };
        if let Some(column) = self.caret {
            let input = self.input.expect("composition layout has input");
            let width = (options.cell_width / 10).max(1);
            let x = (column * options.cell_width).min(input.columns * options.cell_width - width);
            push_rectangle(
                &mut row.decorations,
                Rectangle {
                    x: x as f32,
                    y: (range.row * options.cell_height) as f32,
                    width: width as f32,
                    height: options.cell_height as f32,
                    color: input.foreground,
                    opacity: 255,
                },
                options,
                budget,
            )?;
        }
        Ok(())
    }

    fn rect(&self, options: &RenderOptions) -> Option<ImeRect> {
        let input = self.input?;
        if input.column >= input.columns || input.row >= input.rows {
            return None;
        }
        let column = self
            .caret
            .map(|column| column.min(input.columns - 1))
            .unwrap_or_else(|| self.range.map_or(input.column, |range| range.end - 1));
        Some(ImeRect {
            x: options.padding + column * options.cell_width,
            y: options.padding + input.row * options.cell_height,
            width: options.cell_width,
            height: options.cell_height,
        })
    }
}

impl Scene {
    pub(crate) fn ime_rect(&self) -> Option<ImeRect> {
        self.ime.rect(&self.options)
    }
}

#[cfg(feature = "render-cpu")]
impl crate::headless::Target {
    /// Override plain native preedit with rich renderer-local composition.
    /// `None` restores native preedit. Changes appear on the next render.
    /// Invalid input leaves the previous composition unchanged.
    pub fn set_composition(&mut self, composition: Option<ImeComposition>) -> Result<()> {
        self.scene
            .ime
            .set_composition(composition, &self.scene.options)
    }

    /// Cancel the overlay without committing input or changing native preedit.
    /// Call `set_composition(None)` to resume native preedit rendering.
    pub fn cancel_composition(&mut self) {
        self.scene.ime.cancel_composition();
    }

    /// Return the candidate-window anchor from the most recently captured source.
    /// Hidden terminal cursors still provide anchors. Off-screen cursors do not.
    pub fn ime_rect(&self) -> Option<ImeRect> {
        self.scene.ime_rect()
    }
}

#[cfg(feature = "render-gpu")]
impl crate::wgpu_renderer::GpuRenderer {
    /// Override plain native preedit with rich renderer-local composition.
    /// `None` restores native preedit. Changes appear on the next encode.
    /// Invalid input leaves the previous composition unchanged.
    pub fn set_composition(&mut self, composition: Option<ImeComposition>) -> Result<()> {
        self.scene
            .ime
            .set_composition(composition, &self.scene.options)
    }

    /// Cancel the overlay without committing input or changing native preedit.
    /// Call `set_composition(None)` to resume native preedit rendering.
    pub fn cancel_composition(&mut self) {
        self.scene.ime.cancel_composition();
    }

    /// Return the candidate-window anchor from the most recently captured source.
    /// Hidden terminal cursors still provide anchors. Off-screen cursors do not.
    pub fn ime_rect(&self) -> Option<ImeRect> {
        self.scene.ime_rect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cursor, FrameRow, Session, SessionOptions};
    use std::{cell::RefCell, rc::Rc};

    fn options() -> RenderOptions {
        RenderOptions {
            cell_width: 10,
            cell_height: 20,
            padding: 3,
            show_cursor: false,
            ..Default::default()
        }
    }

    fn frame(columns: u32, column: u32, preedit: &str) -> Frame {
        Frame {
            columns,
            rows: 2,
            foreground: 0xabcdef,
            background: 0x123456,
            cursor: Cursor {
                column,
                row: 1,
                // Composition and candidate placement do not require cursor visibility.
                visible: false,
                ..Default::default()
            },
            preedit: preedit.into(),
            ..Default::default()
        }
    }

    #[test]
    fn ime_widths_preserve_combining_text_and_anchor_last_visible_cell() {
        let mut ime = ImeState::default();
        let mut dirty = [false; 2];
        let frame = frame(8, 2, "a\u{301}\u{200d}界");
        ime.update(&frame, &mut dirty, &options()).unwrap();
        assert!(ime.active());
        assert_eq!(dirty, [false, true]);
        let cells: Vec<_> = ime.cells(&[], frame.columns, 1).collect();
        assert_eq!(
            cells
                .iter()
                .map(|(x, c)| (*x, c.text.as_str(), c.width))
                .collect::<Vec<_>>(),
            [(2, "a\u{301}\u{200d}", 1), (3, "界", 2), (4, "", 0)]
        );
        assert!(
            cells
                .iter()
                .all(|(_, c)| c.fg == frame.foreground && c.bg == frame.background)
        );
        assert_eq!(cells[0].1.underline, "single");
        assert_eq!(
            ime.rect(&options()),
            Some(ImeRect {
                x: 43,
                y: 23,
                width: 10,
                height: 20
            })
        );
        dirty.fill(false);
        ime.update(&frame, &mut dirty, &options()).unwrap();
        assert_eq!(dirty, [false; 2]);
    }

    #[test]
    fn ime_right_edge_keeps_native_suffix_and_clips_wide_cells() {
        let mut ime = ImeState::default();
        let mut dirty = [false; 2];
        ime.update(&frame(10, 9, "abc界"), &mut dirty, &options())
            .unwrap();
        assert_eq!(
            ime.cells(&[], 10, 1)
                .map(|(x, c)| (x, c.text.as_str()))
                .collect::<Vec<_>>(),
            [(8, "界"), (9, "")]
        );
        assert_eq!(ime.rect(&options()).unwrap().x, 93);
        assert_eq!(ime.clip_span(7, 2, 1), 1);
        assert_eq!(ime.clip_span(8, 2, 1), 2);
        assert!(ime.covers(8, 1));
        assert!(!ime.covers(8, 0));
        assert!(ime.break_run(8, 1));
        assert!(ime.break_run(10, 1));
        assert!(!ime.break_run(9, 1));
        ime.update(&frame(1, 0, "界"), &mut dirty, &options())
            .unwrap();
        let cells: Vec<_> = ime.cells(&[], 1, 1).collect();
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0].1.width, 2);
        assert_eq!(ime.rect(&options()).unwrap().x, 3);
    }

    #[test]
    fn ime_metadata_changes_clear_old_row_and_restore_terminal_cells() {
        let mut ime = ImeState::default();
        let mut dirty = [false; 2];
        let mut frame = frame(8, 2, "a");
        ime.update(&frame, &mut dirty, &options()).unwrap();
        dirty.fill(false);
        frame.cursor.row = 0;
        ime.update(&frame, &mut dirty, &options()).unwrap();
        assert_eq!(dirty, [true, true]);
        dirty.fill(false);
        frame.preedit = "\u{301}".into();
        ime.update(&frame, &mut dirty, &options()).unwrap();
        assert!(!ime.active());
        assert_eq!(dirty, [true, false]);
        let cells = [FrameCell {
            text: "old".into(),
            width: 1,
            ..Default::default()
        }];
        assert!(std::ptr::eq(
            ime.cells(&cells, 8, 0).next().unwrap().1,
            &cells[0]
        ));
        assert_eq!(ime.rect(&options()).unwrap().y, 3);
        frame.cursor.column = frame.columns;
        ime.update(&frame, &mut dirty, &options()).unwrap();
        assert_eq!(ime.rect(&options()), None);
    }

    #[test]
    fn ime_scene_tracks_composition_only_metadata_and_observer_isolation() {
        let options = RenderOptions {
            show_cursor: true,
            ..options()
        };
        let resources = Rc::new(RefCell::new(
            super::super::TextResources::new(&options).unwrap(),
        ));
        let mut scene = Scene::new(resources, options);
        let mut session = Session::replay(SessionOptions {
            columns: 8,
            rows: 2,
            ..Default::default()
        })
        .unwrap();
        session.feed(b"old\x1b[2;3H\x1b[2 q").unwrap();
        let mut view = session.view().unwrap();
        scene
            .update(super::super::Source::Session(&mut session))
            .unwrap();
        session.set_preedit("new").unwrap();
        scene
            .update(super::super::Source::Session(&mut session))
            .unwrap();
        assert_eq!(scene.dirty, [1]);
        assert!(scene.ime.active());
        assert!(scene.rows[1].cursor.is_none());
        assert_eq!(scene.rows[1].text[0].x, 20.0);
        assert_eq!(scene.rows[1].text[0].width, 30.0);
        assert!(!scene.rows[1].underlines.is_empty());
        scene
            .update(super::super::Source::Session(&mut session))
            .unwrap();
        assert!(scene.dirty.is_empty());
        session.set_preedit("").unwrap();
        scene
            .update(super::super::Source::Session(&mut session))
            .unwrap();
        assert_eq!(scene.dirty, [1]);
        assert!(!scene.ime.active());
        assert!(scene.rows[1].text.is_empty());
        assert!(scene.rows[1].cursor.is_some());
        session.set_preedit("local").unwrap();
        scene
            .update(super::super::Source::Session(&mut session))
            .unwrap();
        scene.update(super::super::Source::View(&mut view)).unwrap();
        assert!(!scene.ime.active());
    }

    #[cfg(feature = "render-cpu")]
    #[test]
    fn ime_cpu_retained_output_matches_fresh_after_move_and_cancel() {
        let renderer = crate::headless::Renderer::new(options()).unwrap();
        let mut target = renderer.target();
        assert_eq!(target.ime_rect(), None);
        let mut frame = frame(8, 6, "");
        let baseline = renderer.render_frame(&frame).unwrap();
        frame.preedit = "界".into();
        let composed = target.render_frame(&frame).unwrap();
        assert_ne!(composed.rgba(), baseline.rgba());
        assert_eq!(target.ime_rect().unwrap().x, 73);
        frame.cursor.row = 0;
        frame.cursor.column = 2;
        frame.preedit = "edit".into();
        let fresh = renderer.render_frame(&frame).unwrap();
        assert_eq!(target.render_frame(&frame).unwrap().rgba(), fresh.rgba());
        frame.preedit.clear();
        assert_eq!(target.render_frame(&frame).unwrap().rgba(), baseline.rgba());
        assert_eq!(target.ime_rect().unwrap().x, 23);
    }

    #[test]
    fn ime_scene_draws_sparse_rows_and_bounds_composition_input() {
        let options = options();
        let resources = Rc::new(RefCell::new(
            super::super::TextResources::new(&options).unwrap(),
        ));
        let mut scene = Scene::new(resources, options.clone());
        let mut frame = frame(8, 2, "compose");
        // Detached frames may omit rows and cells. Composition remains visible.
        frame.lines = vec![FrameRow {
            viewport_y: 0,
            ..Default::default()
        }];
        scene.update(super::super::Source::Frame(&frame)).unwrap();
        assert!(!scene.rows[1].text.is_empty());
        assert!(scene.rows[1].cursor.is_none());
        let limited = RenderOptions {
            max_svg_bytes: 1024,
            ..options
        };
        let mut ime = ImeState::default();
        frame.preedit = "x".repeat(1024);
        assert_eq!(
            ime.update(&frame, &mut [false; 2], &limited)
                .unwrap_err()
                .kind(),
            crate::ErrorKind::LimitExceeded
        );
        assert!(!ime.active());
        assert!(ime.cells.is_empty());
    }
}

#[cfg(test)]
#[path = "ime/rich_tests.rs"]
mod rich_tests;
