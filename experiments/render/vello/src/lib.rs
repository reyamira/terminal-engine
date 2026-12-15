use std::{collections::HashMap, sync::Arc};

use glifo::Glyph;
use parley::{
    FontContext, FontStack, FontStyle, FontWeight, Layout, LayoutContext, PositionedLayoutItem,
    StyleProperty,
};
use render_common::{Renderer, Result};
use terminal_engine::{Frame, FrameCell};
use vello_common::{
    TextureId,
    kurbo::{Affine, BezPath, Rect, Stroke},
    paint::{Image, ImageSource, TextureRegion},
    peniko::{
        FontData, ImageQuality, ImageSampler,
        color::{AlphaColor, Srgb},
    },
    pixmap::{PixelMetadata, Pixmap},
};

const CELL_WIDTH: f64 = 10.0;
const CELL_HEIGHT: f64 = 22.0;
const BASELINE: f32 = 16.0;

struct GlyphBatch {
    font: FontData,
    size: f32,
    coords: Vec<i16>,
    glyphs: Vec<Glyph>,
}

/// Both rasterizers use the same Parley shaping, font fallback, and cell placement.
#[derive(Default)]
struct Shaper {
    fonts: FontContext,
    layouts: LayoutContext<()>,
    cache: [HashMap<String, Vec<GlyphBatch>>; 4],
}

impl Shaper {
    fn cell(&mut self, cell: &FrameCell) -> &[GlyphBatch] {
        let style = usize::from(cell.bold) | (usize::from(cell.italic) << 1);
        if !self.cache[style].contains_key(cell.text.as_str()) {
            let mut builder = self
                .layouts
                .ranged_builder(&mut self.fonts, &cell.text, 1.0, true);
            builder.push_default(StyleProperty::FontStack(FontStack::Source(
                "DejaVu Sans Mono, monospace".into(),
            )));
            builder.push_default(StyleProperty::FontSize(16.0));
            builder.push_default(StyleProperty::FontWeight(if cell.bold {
                FontWeight::BOLD
            } else {
                FontWeight::NORMAL
            }));
            builder.push_default(StyleProperty::FontStyle(if cell.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            }));
            let mut layout: Layout<()> = builder.build(&cell.text);
            layout.break_all_lines(None);
            let mut batches = Vec::new();
            for line in layout.lines() {
                for item in line.items() {
                    if let PositionedLayoutItem::GlyphRun(glyph_run) = item {
                        let run = glyph_run.run();
                        let mut offset = glyph_run.offset();
                        let glyphs = glyph_run
                            .glyphs()
                            .map(|glyph| {
                                let result = Glyph {
                                    id: glyph.id,
                                    x: offset + glyph.x,
                                    y: BASELINE - glyph.y,
                                };
                                offset += glyph.advance;
                                result
                            })
                            .collect::<Vec<_>>();
                        if glyphs.iter().any(|glyph| glyph.id == 0) {
                            eprintln!("vello missing glyph: {:?}", cell.text);
                        }
                        batches.push(GlyphBatch {
                            font: run.font().clone(),
                            size: run.font_size(),
                            coords: run.normalized_coords().to_vec(),
                            glyphs,
                        });
                    }
                }
            }
            self.cache[style].insert(cell.text.clone(), batches);
        }
        &self.cache[style][cell.text.as_str()]
    }
}

fn color(rgb: u32) -> AlphaColor<Srgb> {
    AlphaColor::from_rgba8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255)
}

enum Target<'a> {
    Cpu(
        &'a mut vello_cpu::RenderContext,
        &'a mut vello_cpu::Resources,
    ),
    Gpu(&'a mut vello_gpu::Scene, &'a mut vello_gpu::Resources),
}

impl Target<'_> {
    fn rect(&mut self, rect: Rect, rgb: u32) {
        match self {
            Self::Cpu(ctx, _) => {
                ctx.set_transform(Affine::IDENTITY);
                ctx.set_paint(color(rgb));
                ctx.fill_rect(&rect);
            }
            Self::Gpu(ctx, _) => {
                ctx.set_transform(Affine::IDENTITY);
                ctx.set_paint(color(rgb));
                ctx.fill_rect(&rect);
            }
        }
    }

    fn stroke(&mut self, path: &BezPath, rgb: u32) {
        match self {
            Self::Cpu(ctx, _) => {
                ctx.set_transform(Affine::IDENTITY);
                ctx.set_paint(color(rgb));
                ctx.set_stroke(Stroke::new(1.0));
                ctx.stroke_path(path);
            }
            Self::Gpu(ctx, _) => {
                ctx.set_transform(Affine::IDENTITY);
                ctx.set_paint(color(rgb));
                ctx.set_stroke(Stroke::new(1.0));
                ctx.stroke_path(path);
            }
        }
    }

    fn image(&mut self, image: &Image, rect: Rect) {
        let transform = Affine::translate((rect.x0, rect.y0))
            * Affine::scale_non_uniform(rect.width() / 2.0, rect.height() / 2.0);
        match self {
            Self::Cpu(ctx, _) => {
                ctx.set_transform(transform);
                ctx.set_paint(image.clone());
                ctx.fill_rect(&Rect::new(0.0, 0.0, 2.0, 2.0));
            }
            Self::Gpu(ctx, _) => {
                ctx.set_transform(transform);
                ctx.set_paint(image.clone());
                ctx.fill_rect(&Rect::new(0.0, 0.0, 2.0, 2.0));
            }
        }
    }

    fn glyphs(&mut self, batches: &[GlyphBatch], x: f64, y: f64, rgb: u32) -> Result<()> {
        for batch in batches {
            match self {
                Self::Cpu(ctx, resources) => {
                    ctx.set_transform(Affine::translate((x, y)));
                    ctx.set_paint(color(rgb));
                    ctx.glyph_run(resources, &batch.font)
                        .font_size(batch.size)
                        .normalized_coords(&batch.coords)
                        .hint(true)
                        .atlas_cache(true)
                        .fill_glyphs(batch.glyphs.iter().copied())?;
                }
                Self::Gpu(ctx, resources) => {
                    ctx.set_transform(Affine::translate((x, y)));
                    ctx.set_paint(color(rgb));
                    ctx.glyph_run(resources, &batch.font)
                        .font_size(batch.size)
                        .normalized_coords(&batch.coords)
                        .hint(true)
                        .atlas_cache(true)
                        .fill_glyphs(batch.glyphs.iter().copied())?;
                }
            }
        }
        Ok(())
    }
}

fn block_cursor(frame: &Frame, column: usize, row: i32) -> bool {
    frame.cursor.visible
        && frame.cursor.column as usize == column
        && frame.cursor.row as i32 == row
        && frame.cursor.style == "block"
}

fn paint(
    target: &mut Target<'_>,
    shaper: &mut Shaper,
    frame: &Frame,
    width: u32,
    height: u32,
    image: &Image,
) -> Result<()> {
    target.rect(
        Rect::new(0.0, 0.0, width.into(), height.into()),
        frame.background,
    );
    for row in &frame.lines {
        let y = f64::from(row.viewport_y) * CELL_HEIGHT;
        for (column, cell) in row.cells.iter().enumerate() {
            if cell.width == 0 {
                continue;
            }
            let x = column as f64 * CELL_WIDTH;
            let right = x + f64::from(cell.width) * CELL_WIDTH;
            let bg = if block_cursor(frame, column, row.viewport_y) {
                frame.cursor.color.unwrap_or(0x7dd3fc)
            } else if cell.selected {
                0x364f73
            } else {
                cell.bg
            };
            target.rect(Rect::new(x, y, right, y + CELL_HEIGHT), bg);
        }
    }
    for row in &frame.lines {
        let y = f64::from(row.viewport_y) * CELL_HEIGHT;
        for (column, cell) in row.cells.iter().enumerate() {
            if cell.width == 0 {
                continue;
            }
            let x = column as f64 * CELL_WIDTH;
            let right = x + f64::from(cell.width) * CELL_WIDTH;
            let fg = if block_cursor(frame, column, row.viewport_y) {
                cell.bg
            } else if cell.selected {
                0xf4f7ff
            } else {
                cell.fg
            };
            if !cell.text.trim().is_empty() {
                target.glyphs(shaper.cell(cell), x, y, fg)?;
            }
            let decoration = cell.underline_color.unwrap_or(fg);
            match cell.underline {
                "none" | "" => {}
                "double" => {
                    target.rect(Rect::new(x, y + 19.0, right, y + 20.0), decoration);
                    target.rect(Rect::new(x, y + 21.0, right, y + 22.0), decoration);
                }
                "curly" => {
                    let mut path = BezPath::new();
                    path.move_to((x, y + 20.0));
                    let mut xx = x;
                    while xx < right {
                        path.curve_to(
                            (xx + 1.25, y + 18.0),
                            (xx + 3.75, y + 22.0),
                            ((xx + 5.0).min(right), y + 20.0),
                        );
                        xx += 5.0;
                    }
                    target.stroke(&path, decoration);
                }
                "dotted" | "dashed" => {
                    let step = if cell.underline == "dotted" { 2.0 } else { 6.0 };
                    let mut xx = x;
                    while xx < right {
                        target.rect(
                            Rect::new(xx, y + 20.0, (xx + step / 2.0).min(right), y + 21.0),
                            decoration,
                        );
                        xx += step;
                    }
                }
                _ => target.rect(Rect::new(x, y + 20.0, right, y + 21.0), decoration),
            }
            if cell.strikethrough {
                target.rect(Rect::new(x, y + 11.0, right, y + 12.0), fg);
            }
            if cell.overline {
                target.rect(Rect::new(x, y, right, y + 1.0), fg);
            }
        }
    }
    if frame.cursor.visible && frame.cursor.style != "block" {
        let x = f64::from(frame.cursor.column) * CELL_WIDTH;
        let y = f64::from(frame.cursor.row) * CELL_HEIGHT;
        let rgb = frame.cursor.color.unwrap_or(0xffffff);
        match frame.cursor.style {
            "bar" => target.rect(Rect::new(x, y, x + 2.0, y + CELL_HEIGHT), rgb),
            "underline" => target.rect(
                Rect::new(x, y + CELL_HEIGHT - 2.0, x + CELL_WIDTH, y + CELL_HEIGHT),
                rgb,
            ),
            _ => {
                let mut path = BezPath::new();
                path.move_to((x + 0.5, y + 0.5));
                path.line_to((x + 9.5, y + 0.5));
                path.line_to((x + 9.5, y + 21.5));
                path.line_to((x + 0.5, y + 21.5));
                path.close_path();
                target.stroke(&path, rgb);
            }
        }
    }
    for placement in &frame.placements {
        let x = f64::from(placement.column) * CELL_WIDTH + f64::from(placement.offset_x);
        let y = f64::from(placement.row) * CELL_HEIGHT + f64::from(placement.offset_y);
        target.image(
            image,
            Rect::new(
                x,
                y,
                x + f64::from(placement.width),
                y + f64::from(placement.height),
            ),
        );
    }
    Ok(())
}

pub struct CpuRenderer {
    context: vello_cpu::RenderContext,
    resources: vello_cpu::Resources,
    pixels: vello_cpu::Pixmap,
    image: Image,
    shaper: Shaper,
    width: u32,
    height: u32,
}

impl CpuRenderer {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let w = u16::try_from(width)?;
        let h = u16::try_from(height)?;
        let image = Image {
            image: ImageSource::Pixmap(Arc::new(Pixmap::from_parts(
                render_common::KITTY.to_vec(),
                2,
                2,
                PixelMetadata::default(),
            ))),
            sampler: ImageSampler {
                quality: ImageQuality::Low,
                ..Default::default()
            },
        };
        Ok(Self {
            context: vello_cpu::RenderContext::new(w, h),
            resources: Default::default(),
            pixels: vello_cpu::Pixmap::new(w, h),
            image,
            shaper: Default::default(),
            width,
            height,
        })
    }
}

impl Renderer for CpuRenderer {
    fn draw(&mut self, frame: &Frame) -> Result<()> {
        self.context.reset();
        paint(
            &mut Target::Cpu(&mut self.context, &mut self.resources),
            &mut self.shaper,
            frame,
            self.width,
            self.height,
            &self.image,
        )?;
        self.context.flush();
        self.context.render(&mut self.pixels, &mut self.resources);
        Ok(())
    }

    fn rgba(&mut self) -> Result<Vec<u8>> {
        Ok(self.pixels.data_as_u8_slice().to_vec())
    }
}

pub struct GpuRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    image: Image,
    image_bindings: vello_gpu::TextureBindings,
    renderer: vello_gpu::Renderer,
    resources: vello_gpu::Resources,
    scene: vello_gpu::Scene,
    shaper: Shaper,
    readback: wgpu::Buffer,
    stride: u32,
    width: u32,
    height: u32,
}

impl GpuRenderer {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let adapter = adapters
            .into_iter()
            .find(|adapter| {
                matches!(
                    adapter.get_info().device_type,
                    wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
                )
            })
            .ok_or("no hardware Vulkan adapter")?;
        eprintln!("vello GPU adapter: {:?}", adapter.get_info());
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("vello terminal"),
                ..Default::default()
            }))?;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vello terminal native output"),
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
        let (renderer, resources) = vello_gpu::Renderer::new(
            &device,
            &queue,
            &vello_gpu::RenderTargetConfig {
                format: texture.format(),
                width: width.try_into()?,
                height: height.try_into()?,
            },
        );
        let depth_view = renderer.create_depth_texture_view(&vello_gpu::RenderSize {
            width: width.try_into()?,
            height: height.try_into()?,
        });
        let image_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Kitty image resource"),
            size: wgpu::Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &image_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &render_common::KITTY,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(8),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 1,
            },
        );
        let image_id = TextureId(1);
        let image = Image {
            image: ImageSource::external_texture(image_id, TextureRegion::Full, false),
            sampler: ImageSampler {
                quality: ImageQuality::Low,
                ..Default::default()
            },
        };
        let mut image_bindings = vello_gpu::TextureBindings::new();
        image_bindings.insert(image_id, image_texture.create_view(&Default::default()));
        let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vello explicit readback"),
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Ok(Self {
            device,
            queue,
            texture,
            view,
            depth_view,
            image,
            image_bindings,
            renderer,
            resources,
            scene: vello_gpu::Scene::new(width.try_into()?, height.try_into()?),
            shaper: Default::default(),
            readback,
            stride,
            width,
            height,
        })
    }

    /// The rendered RGBA8 texture can be sampled without a CPU round trip.
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }
    pub fn texture_view(&self) -> &wgpu::TextureView {
        &self.view
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
}

impl Renderer for GpuRenderer {
    fn draw(&mut self, frame: &Frame) -> Result<()> {
        self.scene.reset();
        paint(
            &mut Target::Gpu(&mut self.scene, &mut self.resources),
            &mut self.shaper,
            frame,
            self.width,
            self.height,
            &self.image,
        )?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.renderer.render(
            &self.scene,
            &mut self.resources,
            &mut encoder,
            vello_gpu::RenderTarget {
                view: &self.view,
                depth_view: Some(&self.depth_view),
            },
            &self.image_bindings,
            vello_gpu::RenderOptions::default(),
        )?;
        self.queue.submit([encoder.finish()]);
        Ok(())
    }

    fn rgba(&mut self) -> Result<Vec<u8>> {
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.stride),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        self.device.poll(wgpu::PollType::wait_indefinitely())?;
        rx.recv()??;
        let mapped = self.readback.slice(..).get_mapped_range()?;
        let mut result = Vec::with_capacity((self.width * self.height * 4) as usize);
        for row in mapped.chunks_exact(self.stride as usize) {
            result.extend_from_slice(&row[..self.width as usize * 4]);
        }
        drop(mapped);
        self.readback.unmap();
        Ok(result)
    }
}
