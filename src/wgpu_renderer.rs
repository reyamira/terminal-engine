//! Retained GPU rendering on an application-owned wgpu device and queue.
//!
//! Enable `render-gpu` without `render-cpu` for a GPU-only build. Rendering never
//! reads GPU memory. Use [`Readback`] explicitly when CPU pixels are required.
//! All textures, encoders and queues passed here must belong to the same device.

mod batch;
mod budget;
mod damage;
mod effects;
mod images;
mod managed;
mod present;
mod readback;
mod recovery;
mod resources;
#[cfg(test)]
pub(crate) mod tests;

pub use crate::render_core::{
    Appearance, CellColor, CursorRenderState, CursorShape, EmojiPresentation, ImeRect,
    RenderOptions, ShapingBoundary, Source, SynchronizedOutputState, Typography, background::*,
};
pub use batch::GpuBatch;
pub use budget::GpuMemoryUsage;
pub use damage::{PresentationDamageStats, PresentationReceipt, PresentationTarget};
pub use effects::PostprocessShader;
pub use managed::*;
pub use readback::Readback;
pub use resources::{DeviceLossNotifier, GpuResources};
pub use wgpu;

use crate::render_core::{Rectangle, Scene, TextResources, rgb};
use crate::{Error, ErrorKind, Result};
use glyphon::{Resolution, TextArea, TextBounds, TextRenderer, Viewport};
use resources::{FORMAT, PAINT_FORMAT, Resources, TextGroup, Vertex, texture, validate_texture};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}
fn gpu_error(error: impl std::fmt::Display) -> Error {
    Error::new(ErrorKind::Native, error.to_string())
}

const TARGET_USAGE: wgpu::TextureUsages = wgpu::TextureUsages::RENDER_ATTACHMENT
    .union(wgpu::TextureUsages::COPY_SRC)
    .union(wgpu::TextureUsages::COPY_DST)
    .union(wgpu::TextureUsages::TEXTURE_BINDING);

/// A retained terminal texture and per-terminal rendering state.
///
/// Clone [`GpuResources`] to share device pipelines and glyph caches across
/// renderers. Geometry follows the source and [`RenderOptions`], not the session's
/// image-cell metadata. No window, adapter, device, or queue is created here.
pub struct GpuRenderer {
    resources: GpuResources,
    text_group: Rc<RefCell<TextGroup>>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    paint_texture: wgpu::Texture,
    paint_binding: wgpu::BindGroup,
    view: wgpu::TextureView,
    presentation_bindings: RefCell<HashMap<wgpu::TextureFormat, wgpu::BindGroup>>,
    external_target: bool,
    images: images::Images,
    effects: effects::EffectsState,
    pub(crate) scene: Scene,
    viewport: Viewport,
    text_renderer: TextRenderer,
    vertices: Vec<Vertex>,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: u64,
    clear_target: bool,
    previous_output: Option<wgpu::Texture>,
    previous_output_external: bool,
    presentation_damage: damage::DamageState,
    text_epoch: u64,
}

impl GpuRenderer {
    pub fn new(resources: &GpuResources, options: RenderOptions) -> Result<Self> {
        if let Some(error) = resources.device_loss() {
            return Err(error);
        }
        let (width, height) = options.dimensions(1, 1)?;
        let mut shared = resources.0.borrow_mut();
        Self::check_dimensions(&shared.device, width, height)?;
        let text_group = shared.text_group(&options)?;
        let mut group = text_group.borrow_mut();
        let text = group.text.clone();
        let target = texture(
            &shared.device,
            width,
            height,
            "terminal output",
            TARGET_USAGE,
        );
        let (paint_texture, view, paint_binding) = Self::paint_target(
            &shared.device,
            &target,
            false,
            options.appearance.background_alpha(),
            &shared.resolve,
        );
        // Image layers are allocated only when the scene actually contains them.
        let mut viewport = Viewport::new(&shared.device, &shared.cache);
        viewport.update(&shared.queue, Resolution { width, height });
        let text_renderer = TextRenderer::new(
            &mut group.atlas,
            &shared.device,
            wgpu::MultisampleState::default(),
            None,
        );
        let vertex_capacity = 256;
        let vertex_buffer = Self::vertex_buffer(&shared.device, vertex_capacity);
        drop(group);
        Ok(Self {
            resources: resources.clone(),
            text_group,
            device: shared.device.clone(),
            queue: shared.queue.clone(),
            texture: target,
            paint_texture,
            paint_binding,
            view,
            presentation_bindings: RefCell::new(HashMap::new()),
            external_target: false,
            images: images::Images::new(&shared.device, &shared.native_images),
            effects: Default::default(),
            scene: Scene::new(text, options),
            viewport,
            text_renderer,
            vertices: Vec::new(),
            vertex_buffer,
            vertex_capacity,
            clear_target: true,
            previous_output: None,
            previous_output_external: false,
            presentation_damage: damage::DamageState::default(),
            text_epoch: 0,
        })
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    pub fn native_texture(&self) -> &wgpu::Texture {
        &self.texture
    }
    pub fn texture_format(&self) -> wgpu::TextureFormat {
        FORMAT
    }
    pub fn options(&self) -> &RenderOptions {
        &self.scene.options
    }
    pub fn cell_size(&self) -> (u32, u32) {
        (
            self.scene.options.cell_width,
            self.scene.options.cell_height,
        )
    }

    /// The resource pool's reported device loss, if tracking is enabled.
    pub fn device_loss(&self) -> Option<Error> {
        self.resources.device_loss()
    }

    /// Bind an application-owned output texture without copying or reading it.
    ///
    /// The texture must be Rgba8Unorm, single-sample, two-dimensional, with
    /// RENDER_ATTACHMENT, TEXTURE_BINDING, COPY_SRC and COPY_DST usage. Its size
    /// must match the next source's dimensions including padding. A mismatch
    /// returns an error before rendering; this renderer never resizes this texture.
    /// Use [`Self::encode_present`] for BGRA or sRGB surface textures instead.
    pub fn set_target(&mut self, target: wgpu::Texture) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        Self::check_dimensions(&self.device, target.width(), target.height())?;
        self.scene
            .options
            .check_pixels(target.width(), target.height())?;
        validate_texture(&target, target.width(), target.height(), TARGET_USAGE)?;
        if target.format() != FORMAT {
            return Err(invalid("native GPU target format must be Rgba8Unorm"));
        }
        self.replace_output(target, true);
        Ok(())
    }

    /// Return to an automatically resized, renderer-owned texture.
    pub fn use_internal_target(&mut self) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        if !self.external_target {
            return Ok(());
        }
        let width = self.texture.width();
        let height = self.texture.height();
        self.replace_output(
            texture(&self.device, width, height, "terminal output", TARGET_USAGE),
            false,
        );
        Ok(())
    }

    fn replace_output(&mut self, target: wgpu::Texture, external: bool) {
        // The source can enter synchronized output between the last draw and
        // this target switch. Keep that frame until we know whether to copy it.
        if !self.clear_target {
            self.previous_output = Some(self.texture.clone());
            self.previous_output_external = self.external_target;
        }
        self.texture = target;
        (self.paint_texture, self.view, self.paint_binding) = Self::paint_target(
            &self.device,
            &self.texture,
            external,
            self.scene.options.appearance.background_alpha(),
            &self.resources.0.borrow().resolve,
        );
        self.presentation_bindings.get_mut().clear();
        self.external_target = external;
        self.scene.invalidate();
        self.clear_target = true;
    }

    /// Force the next update to repaint every row and padding pixel.
    ///
    /// Call this after abandoning an encoder returned by [`Self::encode`], or
    /// after another producer modifies the output texture.
    pub fn invalidate(&mut self) {
        self.scene.invalidate();
        self.previous_output = None;
        self.clear_target = true;
    }

    /// Earliest host wake-up for a blinking cursor or synchronized output release.
    pub fn next_deadline(&self) -> Option<std::time::Instant> {
        self.scene.next_deadline()
    }

    pub fn synchronized_output(&self) -> SynchronizedOutputState {
        self.scene.sync.state()
    }

    /// Update and submit terminal commands without a GPU wait or readback.
    pub fn render<'a>(&mut self, source: impl Into<Source<'a>>) -> Result<wgpu::SubmissionIndex> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("terminal render"),
            });
        self.encode(source, &mut encoder)?;
        Ok(self.queue.submit([encoder.finish()]))
    }

    /// Encode an update into the caller's command encoder.
    ///
    /// Submit the encoder on this renderer's queue before encoding another update
    /// using the same resource pool. Glyph uploads and vertex uploads use that
    /// queue immediately. The atlas remains pinned until the next update; do not
    /// defer submission across updates. Call [`Self::invalidate`] if you discard
    /// these commands. Submitted GPU commands need not finish before the next call.
    pub fn encode<'a>(
        &mut self,
        source: impl Into<Source<'a>>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        self.resources.ensure_unbatched()?;
        let result = self.encode_inner(source.into(), encoder);
        let result = result.and_then(|()| match self.device_loss() {
            Some(error) => Err(error),
            None => Ok(()),
        });
        if result.is_err() {
            self.invalidate();
        }
        result
    }

    fn check_dimensions(device: &wgpu::Device, width: u32, height: u32) -> Result<()> {
        let limit = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > limit || height > limit {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "terminal dimensions exceed the GPU texture limit",
            ));
        }
        Ok(())
    }

    fn paint_target(
        device: &wgpu::Device,
        output: &wgpu::Texture,
        external: bool,
        alpha: u8,
        resolve: &wgpu::RenderPipeline,
    ) -> (wgpu::Texture, wgpu::TextureView, wgpu::BindGroup) {
        // Opaque output needs no alpha resolve and can paint through an sRGB view.
        let paint = if !external && alpha == 255 {
            output.clone()
        } else {
            texture(
                device,
                output.width(),
                output.height(),
                "terminal linear paint",
                TARGET_USAGE,
            )
        };
        let view = paint.create_view(&wgpu::TextureViewDescriptor {
            format: Some(PAINT_FORMAT),
            ..Default::default()
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terminal alpha resolve"),
            layout: &resolve.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        (paint, view, binding)
    }

    fn resolve_paint(&self, encoder: &mut wgpu::CommandEncoder) {
        if self.paint_texture == self.texture {
            return;
        }
        let output = self.texture.create_view(&Default::default());
        let shared = self.resources.0.borrow();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal alpha resolve"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &output,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&shared.resolve);
        pass.set_bind_group(0, &self.paint_binding, &[]);
        pass.draw(0..3, 0..1);
    }

    fn clear(&self, encoder: &mut wgpu::CommandEncoder, background: u32) {
        let color = rgb(background);
        let alpha = f64::from(self.scene.options.appearance.background_alpha()) / 255.0;
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(fast_srgb8::srgb8_to_f32(color.r())) * alpha,
                        g: f64::from(fast_srgb8::srgb8_to_f32(color.g())) * alpha,
                        b: f64::from(fast_srgb8::srgb8_to_f32(color.b())) * alpha,
                        a: alpha,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }

    fn row_pass<'a>(&self, encoder: &'a mut wgpu::CommandEncoder) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal retained rows"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        })
    }

    fn vertex_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal vertices"),
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn append_rectangle(
        vertices: &mut Vec<Vertex>,
        rect: &Rectangle,
        width: u32,
        height: u32,
        padding: f32,
    ) {
        let left = (rect.x + padding) / width as f32 * 2.0 - 1.0;
        let right = (rect.x + rect.width + padding) / width as f32 * 2.0 - 1.0;
        let top = 1.0 - (rect.y + padding) / height as f32 * 2.0;
        let bottom = 1.0 - (rect.y + rect.height + padding) / height as f32 * 2.0;
        let color = rgb(rect.color);
        let color = [color.r(), color.g(), color.b(), rect.opacity];
        for position in [
            [left, top],
            [left, bottom],
            [right, top],
            [right, top],
            [left, bottom],
            [right, bottom],
        ] {
            vertices.push(Vertex { position, color });
        }
    }

    fn encode_inner(
        &mut self,
        source: Source<'_>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<()> {
        let mut source = source;
        if !self.scene.sync.same_source(&source) {
            self.invalidate();
        }
        let held = self.scene.hold(&mut source)?;
        if held && !self.clear_target {
            return Ok(());
        }
        let frame = source.frame()?;
        let (width, height) = self.scene.options.dimensions(frame.columns, frame.rows)?;
        Self::check_dimensions(&self.device, width, height)?;
        if self.external_target {
            validate_texture(&self.texture, width, height, TARGET_USAGE)?;
        }
        let padding = self.scene.options.padding;
        let viewport_width = width - padding * 2;
        if !self.external_target
            && (self.texture.width() != width || self.texture.height() != height)
        {
            self.texture = texture(&self.device, width, height, "terminal output", TARGET_USAGE);
            (self.paint_texture, self.view, self.paint_binding) = Self::paint_target(
                &self.device,
                &self.texture,
                false,
                self.scene.options.appearance.background_alpha(),
                &self.resources.0.borrow().resolve,
            );
            self.presentation_bindings.get_mut().clear();
            self.clear_target = true;
        }
        let previous = self.previous_output.take();
        if held {
            if let Some(previous) = previous.filter(|old| old.size() == self.texture.size()) {
                if previous != self.texture {
                    encoder.copy_texture_to_texture(
                        previous.as_image_copy(),
                        self.texture.as_image_copy(),
                        previous.size(),
                    );
                }
            } else {
                self.clear(encoder, frame.background);
                self.resolve_paint(encoder);
            }
            self.presentation_damage.record(
                width,
                height,
                padding,
                self.scene.options.cell_height,
                &[],
                true,
            );
            self.clear_target = false;
            return Ok(());
        }
        self.prepare_cache_budget()?;
        let changed =
            self.images
                .update(&mut source, &self.scene.options, &self.device, &self.queue)?;
        self.scene.update_layers(&mut source, Some(changed))?;
        let mut shared = self.resources.0.borrow_mut();
        self.viewport
            .update(&shared.queue, Resolution { width, height });
        if self.clear_target
            || self.effects.active()
            || (!self.scene.dirty.is_empty()
                && self.scene.options.appearance.background_alpha() != 255)
        {
            self.scene.dirty.clear();
            self.scene.dirty.extend(0..self.scene.rows.len());
        }
        if self.scene.dirty.is_empty() {
            return Ok(());
        }
        let mut group = self.text_group.borrow_mut();
        shared.prepare_atlas(&mut group);
        let Resources { device, queue, .. } = &mut *shared;
        let atlas = &mut group.atlas;
        let mut text_resources = self.scene.resources.borrow_mut();
        for &y in &self.scene.dirty {
            for text in &self.scene.rows[y].text {
                text_resources.prepare_custom(&text.buffer)?;
            }
        }
        let TextResources {
            fonts,
            empty,
            swash,
            rasters,
            ..
        } = &mut *text_resources;
        let cell_height = self.scene.options.cell_height;
        let pad = padding as f32;
        self.text_renderer
            .prepare_with_custom(
                device,
                queue,
                fonts,
                atlas,
                &self.viewport,
                self.scene
                    .dirty
                    .iter()
                    .flat_map(|&y| self.scene.rows[y].text.iter())
                    .map(|text| TextArea {
                        buffer: empty,
                        left: text.x + pad,
                        top: text.y + pad,
                        scale: 1.0,
                        bounds: TextBounds {
                            left: (text.x + pad) as i32,
                            top: (text.y + pad) as i32,
                            right: (text.x + text.width + pad) as i32,
                            bottom: (text.y + cell_height as f32 + pad) as i32,
                        },
                        default_color: cosmic_text::Color::rgba(
                            (text.color >> 16) as u8,
                            (text.color >> 8) as u8,
                            text.color as u8,
                            text.opacity,
                        ),
                        custom_glyphs: text.buffer.custom.get().unwrap(),
                        background_luminance: text.background_luminance,
                    }),
                swash,
                |request| Some(rasters[request.id as usize].clone()),
            )
            .map_err(gpu_error)?;
        self.vertices.clear();
        let full = self.scene.dirty.len() == self.scene.rows.len();
        if !full && self.scene.background_layer.pixels.is_none() {
            for &y in &self.scene.dirty {
                Self::append_rectangle(
                    &mut self.vertices,
                    &Rectangle {
                        x: 0.0,
                        y: y as f32 * cell_height as f32,
                        width: viewport_width as f32,
                        height: cell_height as f32,
                        color: self.scene.background,
                        opacity: 255,
                    },
                    width,
                    height,
                    pad,
                );
            }
        }
        let base_end = self.vertices.len() as u32;
        for &y in &self.scene.dirty {
            let row = &self.scene.rows[y];
            for rect in &row.backgrounds {
                Self::append_rectangle(&mut self.vertices, rect, width, height, pad);
            }
        }
        let cells_end = self.vertices.len() as u32;
        for &y in &self.scene.dirty {
            let row = &self.scene.rows[y];
            if let Some(cursor) = &row.cursor {
                Self::append_rectangle(&mut self.vertices, cursor, width, height, pad);
            }
        }
        for &y in &self.scene.dirty {
            for rect in &self.scene.rows[y].underlines {
                Self::append_rectangle(&mut self.vertices, rect, width, height, pad);
            }
        }
        let underline_end = self.vertices.len() as u32;
        for &y in &self.scene.dirty {
            for rect in &self.scene.rows[y].decorations {
                Self::append_rectangle(&mut self.vertices, rect, width, height, pad);
            }
        }
        let decoration_end = self.vertices.len() as u32;
        let bytes = bytemuck::cast_slice(&self.vertices);
        if bytes.len() as u64 > device.limits().max_buffer_size {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "terminal vertex buffer exceeds GPU limit",
            ));
        }
        if bytes.len() as u64 > self.vertex_capacity {
            self.vertex_capacity = (bytes.len() as u64)
                .next_power_of_two()
                .min(device.limits().max_buffer_size);
            self.vertex_buffer = Self::vertex_buffer(device, self.vertex_capacity);
        }
        if !bytes.is_empty() {
            queue.write_buffer(&self.vertex_buffer, 0, bytes);
        }
        drop(text_resources);
        drop(group);
        drop(shared);
        if full {
            self.clear(encoder, self.scene.background);
        }
        self.encode_background(encoder)?;
        // Only split the ordinary text pass when an image interrupts paint order.
        let mut start = 0;
        for (layer, end) in [
            (images::Layer::BelowBackground, base_end),
            (images::Layer::BelowText, cells_end),
        ] {
            if self.images.has_layer(layer) {
                if start < end {
                    let shared = self.resources.0.borrow();
                    let mut pass = self.row_pass(encoder);
                    pass.set_pipeline(&shared.rectangles);
                    pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
                    pass.draw(start..end, 0..1);
                }
                self.encode_native_images(encoder, layer)?;
                start = end;
            }
        }
        {
            let shared = self.resources.0.borrow();
            let group = self.text_group.borrow();
            let rectangles = &shared.rectangles;
            let atlas = &group.atlas;
            let mut pass = self.row_pass(encoder);
            pass.set_pipeline(rectangles);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(start..underline_end, 0..1);
            self.text_renderer
                .render(atlas, &self.viewport, &mut pass)
                .map_err(gpu_error)?;
            pass.set_pipeline(rectangles);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(underline_end..decoration_end, 0..1);
        }
        self.encode_native_images(encoder, images::Layer::AboveText)?;
        self.resolve_paint(encoder);
        self.encode_effects(encoder)?;
        self.presentation_damage.record(
            width,
            height,
            padding,
            cell_height,
            &self.scene.dirty,
            self.clear_target || self.scene.dirty.len() == self.scene.rows.len(),
        );
        self.clear_target = false;
        Ok(())
    }
}
