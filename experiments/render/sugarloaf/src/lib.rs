mod fonts;
mod gpu;
mod grid;

use fonts::Fonts;
pub use gpu::GpuTarget;
use grid::Grid;
use render_common::{Result, ViewRenderer, images::Layers};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use sugarloaf_grid::grid::{
    atlas::{AtlasSlot, GlyphKey, RasterizedGlyph},
    cell::{CellBg, CellText, GridUniforms},
    cpu::CpuGridRenderer,
    webgpu::WgpuGridRenderer,
};
use terminal_engine::{Frame, FrameDeltaCursor, FrameRowDelta, View};

const CELL_W: f32 = 10.0;
const CELL_H: f32 = 22.0;
const FONT_SIZE: f32 = 16.0;
fn rgba(rgb: u32) -> [u8; 4] {
    [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255]
}
fn normalized(rgb: u32) -> [f32; 4] {
    rgba(rgb).map(|c| c as f32 / 255.0)
}

fn dirty_spans(dirty: &[bool]) -> impl Iterator<Item = (u32, u32)> + '_ {
    let mut next = 0;
    std::iter::from_fn(move || {
        while next < dirty.len() && !dirty[next] {
            next += 1;
        }
        let start = next;
        while next < dirty.len() && dirty[next] {
            next += 1;
        }
        (start < next).then_some((start as u32, next as u32))
    })
}

/// Fonts, shape results, raster pixels, and the native GPU context outlive each viewport.
#[derive(Clone)]
pub struct SharedResources(Rc<RefCell<Resources>>);
struct Resources {
    fonts: Fonts,
    gpu: Option<gpu::Device>,
}
impl SharedResources {
    pub fn new() -> Result<Self> {
        Ok(Self(Rc::new(RefCell::new(Resources {
            fonts: Fonts::new()?,
            gpu: None,
        }))))
    }
    pub fn renderer(&self, gpu: bool, width: u32, height: u32) -> Result<SugarloafRenderer> {
        SugarloafRenderer::with_resources(self.clone(), gpu, width, height)
    }
}

pub struct SugarloafRenderer {
    width: u32,
    height: u32,
    grid: Grid,
    target: Option<GpuTarget>,
    pixels: Vec<u32>,
    resources: SharedResources,
    delta: FrameDeltaCursor,
    dirty: Vec<bool>,
    paint: Vec<bool>,
    row_bounds: Vec<(i32, i32)>,
    colors: HashMap<GlyphKey, bool>,
    bg: Vec<CellBg>,
    fg: Vec<CellText>,
    layers: Layers,
    cursor: String,
    cursor_row: Option<u32>,
    background: Option<u32>,
}
impl SugarloafRenderer {
    fn with_resources(
        resources: SharedResources,
        gpu: bool,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let target = if gpu {
            let mut shared = resources.0.borrow_mut();
            if shared.gpu.is_none() {
                shared.gpu = Some(gpu::Device::new()?);
            }
            Some(GpuTarget::new(shared.gpu.as_ref().unwrap(), width, height))
        } else {
            None
        };
        let cols = width / CELL_W as u32;
        let rows = height / CELL_H as u32;
        let grid = if let Some(target) = &target {
            Grid::Gpu(WgpuGridRenderer::new(
                target.device.clone(),
                target.queue.clone(),
                wgpu::TextureFormat::Rgba8Unorm,
                cols,
                rows,
            ))
        } else {
            Grid::Cpu(CpuGridRenderer::new(cols, rows))
        };
        Ok(Self {
            width,
            height,
            grid,
            target,
            resources,
            pixels: if gpu {
                Vec::new()
            } else {
                vec![0; (width * height) as usize]
            },
            delta: FrameDeltaCursor::new(),
            dirty: vec![false; rows as usize],
            paint: vec![false; rows as usize],
            row_bounds: vec![(0, CELL_H as i32); rows as usize],
            colors: HashMap::new(),
            bg: Vec::with_capacity(cols as usize),
            fg: Vec::with_capacity(cols as usize),
            layers: Layers::default(),
            cursor: String::new(),
            cursor_row: None,
            background: None,
        })
    }
    pub fn gpu_target(&self) -> Option<&GpuTarget> {
        self.target.as_ref()
    }
    fn glyph(&mut self, font: usize, glyph: u32) -> Result<(AtlasSlot, bool)> {
        let key = GlyphKey {
            font_id: font as u32,
            glyph_id: glyph,
            size_bucket: (FONT_SIZE * 4.0) as u16,
        };
        if let Some(&color) = self.colors.get(&key) {
            if let Some(slot) = self.grid.lookup(key, color) {
                return Ok((slot, color));
            }
        }
        let image = self.resources.0.borrow_mut().fonts.raster(key);
        let color = image.content == swash::scale::image::Content::Color;
        let slot = self.grid.insert(
            key,
            RasterizedGlyph {
                width: image.placement.width as u16,
                height: image.placement.height as u16,
                bearing_x: image.placement.left as i16,
                bearing_y: Fonts::bearing_y(image.placement.top),
                bytes: &image.data,
            },
            color,
        )?;
        self.colors.insert(key, color);
        Ok((slot, color))
    }
    fn rect(
        &mut self,
        col: u32,
        row: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        color: u32,
    ) -> Result<CellText> {
        let key = GlyphKey {
            font_id: u32::MAX,
            glyph_id: (width << 16) | height,
            size_bucket: 0,
        };
        let slot = if let Some(slot) = self.grid.lookup(key, false) {
            slot
        } else {
            self.grid.insert(
                key,
                RasterizedGlyph {
                    width: width as u16,
                    height: height as u16,
                    bearing_x: 0,
                    bearing_y: 0,
                    bytes: &vec![255; (width * height) as usize],
                },
                false,
            )?
        };
        Ok(CellText {
            glyph_pos: [slot.x as u32, slot.y as u32],
            glyph_size: [width, height],
            bearings: [x as i16, CELL_H as i16 - y as i16],
            grid_pos: [col as u16, row as u16],
            color: rgba(color),
            bools: CellText::BOOL_IS_CURSOR_GLYPH,
            ..Default::default()
        })
    }
    fn row(&mut self, frame: &Frame, row: usize) -> Result<()> {
        self.bg.clear();
        self.fg.clear();
        let line = &frame.lines[row];
        let mut run = String::new();
        let mut columns = Vec::new();
        let mut run_font = 0;
        let mut run_color = 0;
        let mut run_style = (false, false);
        let mut previous_end = 0;
        for (col, cell) in line.cells.iter().enumerate() {
            let (fg, bg) = if cell.selected {
                (0xf4f7ff, 0x364f73)
            } else {
                (cell.fg, cell.bg)
            };
            self.bg.push(CellBg { rgba: rgba(bg) });
            if cell.width == 0 {
                continue;
            }
            let mut rectangles = Vec::new();
            let is_grid = render_common::grid::rectangles(
                &cell.text,
                &cell.underline,
                u32::from(cell.width) * CELL_W as u32,
                CELL_H as u32,
                16,
                |x, y, w, h, underline| rectangles.push((x, y, w, h, underline)),
            );
            let font = if is_grid || cell.text.is_empty() {
                None
            } else {
                Some(self.resources.0.borrow_mut().fonts.choose(
                    &cell.text,
                    cell.bold,
                    cell.italic,
                )?)
            };
            let style = (cell.bold, cell.italic);
            if !run.is_empty()
                && (font != Some(run_font)
                    || run_color != fg
                    || run_style != style
                    || previous_end != col)
            {
                self.emit_run(
                    run_font,
                    &run,
                    &columns,
                    previous_end as u32,
                    row,
                    run_color,
                )?;
                run.clear();
                columns.clear();
            }
            if let Some(font) = font {
                run_font = font;
                run_color = fg;
                run_style = style;
                columns.push((run.len() as u32, col as u32));
                run.push_str(&cell.text);
                previous_end = col + cell.width as usize;
            }
            for (x, y, w, h, underline) in rectangles {
                let color = if underline {
                    cell.underline_color.unwrap_or(fg)
                } else {
                    fg
                };
                let rect = self.rect(col as u32, row as u32, x, y, w, h, color)?;
                self.fg.push(rect);
            }
            let width = u32::from(cell.width) * CELL_W as u32;
            if cell.strikethrough {
                let rect = self.rect(col as u32, row as u32, 0, 10, width, 1, fg)?;
                self.fg.push(rect);
            }
            if cell.overline {
                let rect = self.rect(col as u32, row as u32, 0, 1, width, 1, fg)?;
                self.fg.push(rect);
            }
        }
        if !run.is_empty() {
            self.emit_run(
                run_font,
                &run,
                &columns,
                previous_end as u32,
                row,
                run_color,
            )?;
        }
        self.bg.resize(
            frame.columns as usize,
            CellBg {
                rgba: rgba(frame.background),
            },
        );
        self.grid.write_row(row as u32, &self.bg, &self.fg);
        let mut bounds = (0, CELL_H as i32);
        for glyph in &self.fg {
            let top = CELL_H as i32 - i32::from(glyph.bearings[1]);
            bounds.0 = bounds.0.min(top);
            bounds.1 = bounds.1.max(top + glyph.glyph_size[1] as i32);
        }
        let old = std::mem::replace(&mut self.row_bounds[row], bounds);
        let top = (row as i32 * CELL_H as i32 + old.0.min(bounds.0)).max(0) as usize;
        let bottom = (row as i32 * CELL_H as i32 + old.1.max(bounds.1)).max(0) as usize;
        let end = bottom.div_ceil(CELL_H as usize).min(self.paint.len());
        self.paint[top / CELL_H as usize..end].fill(true);
        Ok(())
    }
    fn emit_run(
        &mut self,
        font: usize,
        run: &str,
        columns: &[(u32, u32)],
        end_column: u32,
        row: usize,
        color: u32,
    ) -> Result<()> {
        let glyphs = self
            .resources
            .0
            .borrow_mut()
            .fonts
            .shape(font, run, columns, end_column)?;
        for glyph in glyphs.iter() {
            let (slot, is_color) = self.glyph(font, glyph.glyph)?;
            self.fg.push(CellText {
                glyph_pos: [slot.x as u32, slot.y as u32],
                glyph_size: [slot.w as u32, slot.h as u32],
                bearings: [slot.bearing_x + glyph.x, slot.bearing_y + glyph.y],
                grid_pos: [glyph.column as u16, row as u16],
                color: rgba(color),
                atlas: is_color as u8,
                page: slot.page,
                ..Default::default()
            });
        }
        Ok(())
    }
}
impl ViewRenderer for SugarloafRenderer {
    fn cell_size(&self) -> (u32, u32) {
        (CELL_W as u32, CELL_H as u32)
    }
    fn draw_view(&mut self, view: &mut View) -> Result<()> {
        let images_changed = self.layers.update(view, CELL_W as u32, CELL_H as u32)?;
        let delta = view.frame_delta(&mut self.delta)?;
        self.dirty
            .fill(delta.is_reset() || self.background != Some(delta.metadata.background));
        for change in delta.rows {
            let y = match change {
                FrameRowDelta::Replace { row, .. } => row.viewport_y,
                FrameRowDelta::Reuse { to_y, .. } => to_y,
            };
            if let Some(dirty) = usize::try_from(y).ok().and_then(|y| self.dirty.get_mut(y)) {
                *dirty = true;
            }
        }
        let frame = view.frame()?;
        if frame.columns * CELL_W as u32 != self.width || frame.rows * CELL_H as u32 != self.height
        {
            return Err("frame does not match Sugarloaf grid".into());
        }
        self.background = Some(frame.background);
        let cursor_key = format!("{:?}", frame.cursor);
        if cursor_key != self.cursor {
            for row in [
                self.cursor_row,
                frame.cursor.visible.then_some(frame.cursor.row),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(dirty) = self.dirty.get_mut(row as usize) {
                    *dirty = true;
                }
            }
            self.cursor_row = frame.cursor.visible.then_some(frame.cursor.row);
            self.cursor = cursor_key;
        }
        let changed = images_changed || self.dirty.iter().any(|&dirty| dirty);
        if !changed {
            return Ok(());
        }
        self.paint.clone_from(&self.dirty);
        for row in 0..frame.lines.len() {
            if self.dirty[row] {
                self.row(frame, row)?;
            }
        }
        // Layer composition changes pixels, not shaped row content.
        if images_changed || self.layers.under.is_some() || self.layers.over.is_some() {
            self.paint.fill(true);
        }
        let mut uniforms: GridUniforms = bytemuck::Zeroable::zeroed();
        uniforms.projection = [
            2.0 / self.width as f32,
            0.,
            0.,
            0.,
            0.,
            -2.0 / self.height as f32,
            0.,
            0.,
            0.,
            0.,
            1.,
            0.,
            -1.,
            1.,
            0.,
            1.,
        ];
        uniforms.cell_size = [CELL_W, CELL_H];
        uniforms.grid_size = [frame.columns, frame.rows];
        uniforms.input_colorspace = 1;
        uniforms.cursor_pos = [u32::MAX; 2];
        let cursor = &frame.cursor;
        let mut cursors = Vec::new();
        let mut block = Vec::new();
        if cursor.visible && cursor.column < frame.columns && cursor.row < frame.rows {
            let color = cursor.color.unwrap_or(0x7dd3fc);
            if cursor.style == "block" {
                uniforms.cursor_pos = [cursor.column, cursor.row];
                uniforms.cursor_bg_color = normalized(color);
                uniforms.cursor_color = normalized(frame.background);
                if self.layers.under.is_some() {
                    block.push(self.rect(cursor.column, cursor.row, 0, 0, 10, 22, color)?);
                }
            } else {
                let (w, y, h) = if cursor.style == "bar" {
                    (2, 0, 22)
                } else {
                    (10, 20, 2)
                };
                cursors.push(self.rect(cursor.column, cursor.row, 0, y, w, h, color)?);
            }
        }
        self.grid.cursor(&block, &cursors);
        match &mut self.grid {
            Grid::Cpu(grid) => {
                if let Some(under) = &self.layers.under {
                    for (pixel, source) in self.pixels.iter_mut().zip(under.data().chunks_exact(4))
                    {
                        *pixel = (u32::from(source[0]) << 16)
                            | (u32::from(source[1]) << 8)
                            | u32::from(source[2]);
                    }
                    grid.render_text(&mut self.pixels, self.width, self.height, &uniforms);
                } else {
                    for (first, end) in dirty_spans(&self.paint) {
                        let start = first as usize * CELL_H as usize * self.width as usize;
                        let end_pixel = end as usize * CELL_H as usize * self.width as usize;
                        let pixels = &mut self.pixels[start..end_pixel];
                        pixels.fill(frame.background);
                        let mut clipped = uniforms;
                        clipped.grid_padding[0] = -(first as f32 * CELL_H);
                        let height = (end - first) * CELL_H as u32;
                        grid.render_bg(pixels, self.width, height, &clipped);
                        grid.render_text(pixels, self.width, height, &clipped);
                    }
                }
                if let Some(over) = &self.layers.over {
                    for (pixel, source) in self.pixels.iter_mut().zip(over.data().chunks_exact(4)) {
                        let inverse = 255 - u32::from(source[3]);
                        let blend = |shift: u32| {
                            u32::from(source[shift as usize])
                                + (((*pixel >> (16 - shift * 8)) & 255u32) * inverse + 127) / 255
                        };
                        *pixel = (blend(0) << 16) | (blend(1) << 8) | blend(2);
                    }
                }
            }
            Grid::Gpu(grid) => {
                let target = self.target.as_ref().unwrap();
                if let Some(under) = &self.layers.under {
                    target.upload(under, false);
                }
                if let Some(over) = &self.layers.over {
                    target.upload(over, true);
                }
                let mut encoder = target.device.create_command_encoder(&Default::default());
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("Sugarloaf incremental rows"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &target.view,
                            resolve_target: None,
                            depth_slice: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    });
                    grid.prepare(&uniforms);
                    for (first, end) in dirty_spans(&self.paint) {
                        pass.set_scissor_rect(
                            0,
                            first * CELL_H as u32,
                            self.width,
                            (end - first) * CELL_H as u32,
                        );
                        if self.layers.under.is_none() {
                            grid.render_bg(&mut pass, &uniforms);
                        }
                        grid.render_text(&mut pass, &uniforms);
                    }
                    if self.layers.over.is_some() {
                        pass.set_scissor_rect(0, 0, self.width, self.height);
                        target.overlay(&mut pass);
                    }
                }
                target.queue.submit([encoder.finish()]);
            }
        }
        Ok(())
    }
    fn read(&mut self) -> Result<Vec<u8>> {
        if let Some(target) = &self.target {
            target.read()
        } else {
            Ok(self.pixels.iter().flat_map(|&p| rgba(p)).collect())
        }
    }
}

#[cfg(test)]
mod tests;
