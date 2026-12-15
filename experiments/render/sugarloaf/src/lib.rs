use render_common::{Result, ViewRenderer};
use std::collections::HashMap;
use sugarloaf_grid::grid::{
    atlas::{AtlasSlot, GlyphKey, RasterizedGlyph},
    cell::{CellBg, CellText, GridUniforms},
    cpu::CpuGridRenderer,
    webgpu::WgpuGridRenderer,
};
use swash::{
    CacheKey, FontRef,
    scale::{Render, ScaleContext, Source, StrikeWith, image::Content},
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

struct Font {
    data: Vec<u8>,
    index: u32,
    offset: u32,
    key: CacheKey,
}
impl Font {
    fn as_ref(&self) -> FontRef<'_> {
        FontRef {
            data: &self.data,
            offset: self.offset,
            key: self.key,
        }
    }
    fn covers(&self, text: &str) -> bool {
        text.chars()
            .all(|c| c == '\u{fe0f}' || c == '\u{200d}' || self.as_ref().charmap().map(c) != 0)
    }
}
struct Fonts {
    db: fontdb::Database,
    loaded: Vec<Font>,
    ids: HashMap<fontdb::ID, usize>,
    primary: [usize; 4],
    fallback: HashMap<(String, bool, bool), usize>,
    scale: ScaleContext,
}
impl Fonts {
    fn new() -> Result<Self> {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let mut fonts = Self {
            db,
            loaded: Vec::new(),
            ids: HashMap::new(),
            primary: [0; 4],
            fallback: HashMap::new(),
            scale: ScaleContext::new(),
        };
        for style in 0..4 {
            let id = fonts
                .db
                .query(&fontdb::Query {
                    families: &[fontdb::Family::Name("DejaVu Sans Mono")],
                    weight: if style & 1 != 0 {
                        fontdb::Weight::BOLD
                    } else {
                        fontdb::Weight::NORMAL
                    },
                    style: if style & 2 != 0 {
                        fontdb::Style::Italic
                    } else {
                        fontdb::Style::Normal
                    },
                    ..Default::default()
                })
                .ok_or("DejaVu Sans Mono is required")?;
            fonts.primary[style] = fonts.load(id)?;
        }
        Ok(fonts)
    }
    fn load(&mut self, id: fontdb::ID) -> Result<usize> {
        if let Some(&index) = self.ids.get(&id) {
            return Ok(index);
        }
        let font = self
            .db
            .with_face_data(id, |data, index| {
                let font = FontRef::from_index(data, index as usize)?;
                Some(Font {
                    data: data.to_vec(),
                    index,
                    offset: font.offset,
                    key: CacheKey::new(),
                })
            })
            .flatten()
            .ok_or("cannot load system font")?;
        let index = self.loaded.len();
        self.loaded.push(font);
        self.ids.insert(id, index);
        Ok(index)
    }
    fn choose(&mut self, text: &str, bold: bool, italic: bool) -> Result<usize> {
        let primary = self.primary[bold as usize | ((italic as usize) << 1)];
        if self.loaded[primary].covers(text) {
            return Ok(primary);
        }
        let cache_key = (text.to_owned(), bold, italic);
        if let Some(&font) = self.fallback.get(&cache_key) {
            return Ok(font);
        }
        let id = self.db.faces().find_map(|face| {
            self.db
                .with_face_data(face.id, |data, index| {
                    let face_ref = rustybuzz::Face::from_slice(data, index)?;
                    text.chars()
                        .all(|c| {
                            c == '\u{fe0f}' || c == '\u{200d}' || face_ref.glyph_index(c).is_some()
                        })
                        .then_some(face.id)
                })
                .flatten()
        });
        let font = if let Some(id) = id {
            let family = self
                .db
                .face(id)
                .and_then(|face| face.families.first())
                .map(|(name, _)| name.clone());
            let styled = family
                .as_ref()
                .and_then(|name| {
                    self.db.query(&fontdb::Query {
                        families: &[fontdb::Family::Name(name)],
                        weight: if bold {
                            fontdb::Weight::BOLD
                        } else {
                            fontdb::Weight::NORMAL
                        },
                        style: if italic {
                            fontdb::Style::Italic
                        } else {
                            fontdb::Style::Normal
                        },
                        ..Default::default()
                    })
                })
                .unwrap_or(id);
            let font = self.load(styled)?;
            if self.loaded[font].covers(text) {
                font
            } else {
                self.load(id)?
            }
        } else {
            eprintln!("fidelity: no installed font covers {text:?}");
            primary
        };
        self.fallback.insert(cache_key, font);
        Ok(font)
    }
}

pub struct GpuTarget {
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    readback: wgpu::Buffer,
    stride: u32,
}
impl GpuTarget {
    fn new(width: u32, height: u32) -> Result<Self> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            return Err("hardware GPU required; software adapter rejected".into());
        }
        eprintln!("Sugarloaf GPU adapter: {info:?}");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Sugarloaf offscreen native texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let stride = (width * 4).div_ceil(256) * 256;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Sugarloaf explicit readback"),
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Ok(Self {
            device,
            queue,
            texture,
            view,
            readback,
            stride,
        })
    }
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }
    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
}

enum Grid {
    Cpu(CpuGridRenderer),
    Gpu(WgpuGridRenderer),
}
impl Grid {
    fn lookup(&self, key: GlyphKey, color: bool) -> Option<AtlasSlot> {
        match self {
            Self::Cpu(g) => {
                if color {
                    g.lookup_glyph_color(key)
                } else {
                    g.lookup_glyph(key)
                }
            }
            Self::Gpu(g) => {
                if color {
                    g.lookup_glyph_color(key)
                } else {
                    g.lookup_glyph(key)
                }
            }
        }
    }
    fn insert(
        &mut self,
        key: GlyphKey,
        bitmap: RasterizedGlyph<'_>,
        color: bool,
    ) -> Result<AtlasSlot> {
        match self {
            Self::Cpu(g) => {
                if color {
                    g.insert_glyph_color(key, bitmap)
                } else {
                    g.insert_glyph(key, bitmap)
                }
            }
            Self::Gpu(g) => {
                if color {
                    g.insert_glyph_color(key, bitmap)
                } else {
                    g.insert_glyph(key, bitmap)
                }
            }
        }
        .ok_or_else(|| "Sugarloaf glyph atlas is full".into())
    }
    fn write_row(&mut self, row: u32, bg: &[CellBg], fg: &[CellText]) {
        match self {
            Self::Cpu(g) => g.write_row(row, bg, fg),
            Self::Gpu(g) => g.write_row(row, bg, fg),
        }
    }
    fn cursor(&mut self, cells: &[CellText]) {
        match self {
            Self::Cpu(g) => g.set_cursor(&[], cells),
            Self::Gpu(g) => g.set_cursor(&[], cells),
        }
    }
}

pub struct SugarloafRenderer {
    width: u32,
    height: u32,
    grid: Grid,
    target: Option<GpuTarget>,
    pixels: Vec<u32>,
    fonts: Fonts,
    delta: FrameDeltaCursor,
    dirty: Vec<bool>,
    colors: HashMap<GlyphKey, bool>,
    shaped: [HashMap<String, Vec<CellText>>; 4],
    bg: Vec<CellBg>,
    fg: Vec<CellText>,
}
impl SugarloafRenderer {
    pub fn new(gpu: bool, width: u32, height: u32) -> Result<Self> {
        let target = gpu.then(|| GpuTarget::new(width, height)).transpose()?;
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
            pixels: if gpu {
                Vec::new()
            } else {
                vec![0; (width * height) as usize]
            },
            fonts: Fonts::new()?,
            delta: FrameDeltaCursor::new(),
            dirty: vec![false; rows as usize],
            colors: HashMap::new(),
            shaped: std::array::from_fn(|_| HashMap::new()),
            bg: Vec::with_capacity(cols as usize),
            fg: Vec::with_capacity(cols as usize),
        })
    }
    /// Native wgpu texture and owning device/queue. Draw never reads this texture back.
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
        let font = self.fonts.loaded[font].as_ref();
        let mut scaler = self
            .fonts
            .scale
            .builder(font)
            .size(FONT_SIZE)
            .hint(true)
            .build();
        let image = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ])
        .format(swash::zeno::Format::Alpha)
        .render(&mut scaler, glyph as u16)
        .unwrap_or_default();
        let color = image.content == Content::Color;
        let bitmap = RasterizedGlyph {
            width: image.placement.width as u16,
            height: image.placement.height as u16,
            bearing_x: image.placement.left as i16,
            bearing_y: (CELL_H as i32 - 16 + image.placement.top) as i16,
            bytes: &image.data,
        };
        let slot = self.grid.insert(key, bitmap, color)?;
        self.colors.insert(key, color);
        Ok((slot, color))
    }
    fn rect(
        &mut self,
        col: u32,
        row: u32,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        color: u32,
    ) -> Result<CellText> {
        let key = GlyphKey {
            font_id: u32::MAX,
            glyph_id: (u32::from(width) << 16) | u32::from(height),
            size_bucket: 0,
        };
        let slot = if let Some(slot) = self.grid.lookup(key, false) {
            slot
        } else {
            self.grid.insert(
                key,
                RasterizedGlyph {
                    width,
                    height,
                    bearing_x: 0,
                    bearing_y: 0,
                    bytes: &vec![255; width as usize * height as usize],
                },
                false,
            )?
        };
        Ok(CellText {
            glyph_pos: [slot.x as u32, slot.y as u32],
            glyph_size: [width as u32, height as u32],
            bearings: [x, CELL_H as i16 - y],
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
            if !cell.text.trim().is_empty() {
                let style = cell.bold as usize | ((cell.italic as usize) << 1);
                if !self.shaped[style].contains_key(cell.text.as_str()) {
                    let font = self.fonts.choose(&cell.text, cell.bold, cell.italic)?;
                    let loaded = &self.fonts.loaded[font];
                    let face = rustybuzz::Face::from_slice(&loaded.data, loaded.index)
                        .ok_or("invalid shaping font")?;
                    let scale = FONT_SIZE / face.units_per_em() as f32;
                    let mut buffer = rustybuzz::UnicodeBuffer::new();
                    buffer.push_str(&cell.text);
                    buffer.guess_segment_properties();
                    let shaped = rustybuzz::shape(&face, &[], buffer);
                    let mut x = 0.0f32;
                    let mut glyphs = Vec::with_capacity(shaped.len());
                    for (info, pos) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
                        let (slot, color) = self.glyph(font, info.glyph_id)?;
                        glyphs.push(CellText {
                            glyph_pos: [slot.x as u32, slot.y as u32],
                            glyph_size: [slot.w as u32, slot.h as u32],
                            bearings: [
                                slot.bearing_x + (x + pos.x_offset as f32 * scale).round() as i16,
                                slot.bearing_y + (pos.y_offset as f32 * scale).round() as i16,
                            ],
                            atlas: color as u8,
                            page: slot.page,
                            ..Default::default()
                        });
                        x += pos.x_advance as f32 * scale;
                    }
                    self.shaped[style].insert(cell.text.clone(), glyphs);
                }
                self.fg
                    .extend(
                        self.shaped[style][cell.text.as_str()]
                            .iter()
                            .map(|&glyph| CellText {
                                grid_pos: [col as u16, row as u16],
                                color: rgba(fg),
                                ..glyph
                            }),
                    );
            }
            let width = u16::from(cell.width) * CELL_W as u16;
            if cell.underline != "none" && !cell.underline.is_empty() {
                let line = self.rect(
                    col as u32,
                    row as u32,
                    0,
                    18,
                    width,
                    1,
                    cell.underline_color.unwrap_or(fg),
                )?;
                self.fg.push(line);
                if cell.underline == "double" {
                    let line = self.rect(
                        col as u32,
                        row as u32,
                        0,
                        20,
                        width,
                        1,
                        cell.underline_color.unwrap_or(fg),
                    )?;
                    self.fg.push(line);
                }
            }
            if cell.strikethrough {
                let line = self.rect(col as u32, row as u32, 0, 10, width, 1, fg)?;
                self.fg.push(line);
            }
            if cell.overline {
                let line = self.rect(col as u32, row as u32, 0, 1, width, 1, fg)?;
                self.fg.push(line);
            }
        }
        self.bg.resize(
            frame.columns as usize,
            CellBg {
                rgba: rgba(frame.background),
            },
        );
        self.grid.write_row(row as u32, &self.bg, &self.fg);
        Ok(())
    }
}
impl ViewRenderer for SugarloafRenderer {
    fn cell_size(&self) -> (u32, u32) {
        (CELL_W as u32, CELL_H as u32)
    }
    fn draw_view(&mut self, view: &mut View) -> Result<()> {
        // Selection can change independently of the native row revision.
        // Repaint moved rows at their destination in the fixed GPU grid.
        let delta = view.frame_delta(&mut self.delta)?;
        self.dirty.fill(delta.is_reset());
        for change in delta.rows {
            let y = match change {
                FrameRowDelta::Replace { row, .. } => row.viewport_y,
                FrameRowDelta::Reuse { to_y, .. } => to_y,
            };
            if let Some(dirty) = self.dirty.get_mut(y as usize) {
                *dirty = true;
            }
        }
        let frame = view.frame()?;
        if frame.columns as f32 * CELL_W != self.width as f32
            || frame.rows as f32 * CELL_H != self.height as f32
        {
            return Err("frame does not match fixed Sugarloaf grid".into());
        }
        for row in 0..frame.lines.len() {
            if self.dirty[row] {
                self.row(frame, row)?;
            }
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
        // The source colors are already sRGB. Value 1 avoids the upstream P3 primaries transform.
        uniforms.input_colorspace = 1;
        uniforms.cursor_pos = [u32::MAX; 2];
        let cursor = &frame.cursor;
        let mut cursors = Vec::new();
        if cursor.visible && cursor.column < frame.columns && cursor.row < frame.rows {
            let color = cursor.color.unwrap_or(0x7dd3fc);
            if cursor.style == "block" {
                uniforms.cursor_pos = [cursor.column, cursor.row];
                uniforms.cursor_bg_color = normalized(color);
                uniforms.cursor_color = normalized(frame.background);
            } else {
                let (x, y, w, h) = if cursor.style == "bar" {
                    (0, 0, 2, 22)
                } else {
                    (0, 20, 10, 2)
                };
                cursors.push(self.rect(cursor.column, cursor.row, x, y, w, h, color)?);
            }
        }
        for placement in &frame.placements {
            let key = GlyphKey {
                font_id: u32::MAX - 1,
                glyph_id: placement.width,
                size_bucket: placement.height as u16,
            };
            let slot = if let Some(slot) = self.grid.lookup(key, true) {
                slot
            } else {
                let mut pixels = vec![0; (placement.width * placement.height * 4) as usize];
                for y in 0..placement.height {
                    for x in 0..placement.width {
                        let source = (((y * 2 / placement.height) * 2 + x * 2 / placement.width)
                            * 4) as usize;
                        let destination = ((y * placement.width + x) * 4) as usize;
                        pixels[destination..destination + 4]
                            .copy_from_slice(&render_common::KITTY[source..source + 4]);
                    }
                }
                self.grid.insert(
                    key,
                    RasterizedGlyph {
                        width: placement.width as u16,
                        height: placement.height as u16,
                        bearing_x: 0,
                        bearing_y: 0,
                        bytes: &pixels,
                    },
                    true,
                )?
            };
            cursors.push(CellText {
                glyph_pos: [slot.x as u32, slot.y as u32],
                glyph_size: [slot.w as u32, slot.h as u32],
                bearings: [
                    placement.offset_x as i16,
                    CELL_H as i16 - placement.offset_y as i16,
                ],
                grid_pos: [placement.column as u16, placement.row as u16],
                color: [255; 4],
                atlas: CellText::ATLAS_COLOR,
                ..Default::default()
            });
        }
        self.grid.cursor(&cursors);
        match &mut self.grid {
            Grid::Cpu(grid) => {
                self.pixels.fill(frame.background);
                grid.render_bg(&mut self.pixels, self.width, self.height, &uniforms);
                grid.render_text(&mut self.pixels, self.width, self.height, &uniforms);
            }
            Grid::Gpu(grid) => {
                let target = self.target.as_ref().unwrap();
                let mut encoder = target.device.create_command_encoder(&Default::default());
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("Sugarloaf grid offscreen pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &target.view,
                            resolve_target: None,
                            depth_slice: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    });
                    grid.render_bg(&mut pass, &uniforms);
                    grid.render_text(&mut pass, &uniforms);
                }
                target.queue.submit([encoder.finish()]);
            }
        }
        Ok(())
    }
    fn read(&mut self) -> Result<Vec<u8>> {
        let Some(target) = &self.target else {
            return Ok(self.pixels.iter().flat_map(|&p| rgba(p)).collect());
        };
        let mut encoder = target.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &target.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(target.stride),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        target.queue.submit([encoder.finish()]);
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        target
            .readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = send.send(result);
            });
        target.device.poll(wgpu::PollType::wait_indefinitely())?;
        receive.recv()??;
        let mapped = target.readback.slice(..).get_mapped_range()?;
        let mut pixels = Vec::with_capacity((self.width * self.height * 4) as usize);
        for row in mapped.chunks_exact(target.stride as usize) {
            pixels.extend_from_slice(&row[..self.width as usize * 4]);
        }
        drop(mapped);
        target.readback.unmap();
        Ok(pixels)
    }
}
