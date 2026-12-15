//! Retained GPU rendering on an application-owned wgpu device and queue.
//!
//! Enable `render-gpu` without `headless` for a GPU-only build. Rendering never
//! reads GPU memory. Use [`Readback`] explicitly when CPU pixels are required.
//! All textures, encoders and queues passed here must belong to the same device.

mod readback;
mod resources;
#[cfg(test)]
mod tests;

pub use crate::render_core::{RenderOptions, Source};
pub use readback::Readback;
pub use resources::{DeviceLossNotifier, GpuResources};
pub use wgpu;

use crate::render_core::{Rectangle, Scene, TextResources, rgb};
use crate::{Error, ErrorKind, Result};
use glyphon::{Resolution, TextArea, TextBounds, TextRenderer, Viewport};
use resources::{FORMAT, Resources, TextGroup, Vertex, texture, validate_texture};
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
    view: wgpu::TextureView,
    image_view: Option<wgpu::TextureView>,
    presentation_bindings: RefCell<HashMap<wgpu::TextureFormat, wgpu::BindGroup>>,
    external_target: bool,
    under: Option<wgpu::Texture>,
    over: Option<ImageLayer>,
    scene: Scene,
    viewport: Viewport,
    text_renderer: TextRenderer,
    vertices: Vec<Vertex>,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: u64,
    clear_target: bool,
}

struct ImageLayer {
    texture: wgpu::Texture,
    intermediate: Option<ImageTarget>,
    binding: wgpu::BindGroup,
}

struct ImageTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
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
        let view = target.create_view(&Default::default());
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
            view,
            image_view: None,
            presentation_bindings: RefCell::new(HashMap::new()),
            external_target: false,
            under: None,
            over: None,
            scene: Scene::new(text, options),
            viewport,
            text_renderer,
            vertices: Vec::new(),
            vertex_buffer,
            vertex_capacity,
            clear_target: true,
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
        self.view = target.create_view(&Default::default());
        self.image_view = None;
        self.texture = target;
        self.presentation_bindings.get_mut().clear();
        self.external_target = true;
        self.invalidate();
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
        self.texture = texture(&self.device, width, height, "terminal output", TARGET_USAGE);
        self.view = self.texture.create_view(&Default::default());
        self.image_view = None;
        self.presentation_bindings.get_mut().clear();
        self.external_target = false;
        self.invalidate();
        Ok(())
    }

    /// Force the next update to repaint every row and padding pixel.
    ///
    /// Call this after abandoning an encoder returned by [`Self::encode`], or
    /// after another producer modifies the output texture.
    pub fn invalidate(&mut self) {
        self.scene.invalidate();
        self.clear_target = true;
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

    fn over_layer(shared: &Resources, width: u32, height: u32) -> ImageLayer {
        let texture = texture(
            &shared.device,
            width,
            height,
            "terminal above-text layers",
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let binding = shared.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terminal above-text binding"),
            layout: &shared.image.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture.create_view(
                        &wgpu::TextureViewDescriptor {
                            format: Some(FORMAT.add_srgb_suffix()),
                            ..Default::default()
                        },
                    )),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&shared.image_sampler),
                },
            ],
        });
        ImageLayer {
            texture,
            intermediate: None,
            binding,
        }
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
        let frame = source.frame()?;
        let (width, height) = self.scene.options.dimensions(frame.columns, frame.rows)?;
        Self::check_dimensions(&self.device, width, height)?;
        if self.external_target {
            validate_texture(&self.texture, width, height, TARGET_USAGE)?;
        }
        self.scene.update(source)?;
        let padding = self.scene.options.padding;
        let viewport_width = width - padding * 2;
        let viewport_height = height - padding * 2;
        if !self.external_target
            && (self.texture.width() != width || self.texture.height() != height)
        {
            self.texture = texture(&self.device, width, height, "terminal output", TARGET_USAGE);
            self.view = self.texture.create_view(&Default::default());
            self.image_view = None;
            self.presentation_bindings.get_mut().clear();
            self.clear_target = true;
        }
        let mut shared = self.resources.0.borrow_mut();
        let mut layers_resized = false;
        if self.scene.layers.under.is_some() {
            if self.under.as_ref().is_none_or(|layer| {
                layer.width() != viewport_width || layer.height() != viewport_height
            }) {
                self.under = Some(texture(
                    &shared.device,
                    viewport_width,
                    viewport_height,
                    "terminal below-text layers",
                    wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
                ));
                layers_resized = true;
            }
        } else {
            self.under = None;
        }
        if self.scene.layers.over.is_some() {
            if self.over.as_ref().is_none_or(|layer| {
                layer.texture.width() != viewport_width || layer.texture.height() != viewport_height
            }) {
                self.over = Some(Self::over_layer(&shared, viewport_width, viewport_height));
                layers_resized = true;
            }
        } else {
            self.over = None;
        }
        self.viewport
            .update(&shared.queue, Resolution { width, height });
        if self.clear_target {
            self.scene.dirty.clear();
            self.scene.dirty.extend(0..self.scene.rows.len());
        }
        if self.scene.dirty.is_empty() {
            return Ok(());
        }
        let Resources {
            device,
            queue,
            rectangles,
            image,
            ..
        } = &mut *shared;
        let mut group = self.text_group.borrow_mut();
        let atlas = &mut group.atlas;
        // Previous commands must already be submitted before glyphs become evictable.
        atlas.trim();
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
                        default_color: rgb(text.color),
                        custom_glyphs: text.buffer.custom.get().unwrap(),
                    }),
                swash,
                |request| Some(rasters[request.id as usize].clone()),
            )
            .map_err(gpu_error)?;
        self.vertices.clear();
        for &y in &self.scene.dirty {
            let row = &self.scene.rows[y];
            if self.scene.layers.under.is_none() {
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
                for rect in &row.backgrounds {
                    Self::append_rectangle(&mut self.vertices, rect, width, height, pad);
                }
            }
            if let Some(cursor) = &row.cursor {
                Self::append_rectangle(&mut self.vertices, cursor, width, height, pad);
            }
        }
        let background_end = self.vertices.len() as u32;
        for &y in &self.scene.dirty {
            for rect in &self.scene.rows[y].decorations {
                Self::append_rectangle(&mut self.vertices, rect, width, height, pad);
            }
        }
        let decoration_end = self.vertices.len() as u32;
        if self.scene.layers.over.is_some() {
            for uv in [
                [0.0, 0.0],
                [0.0, 1.0],
                [1.0, 0.0],
                [1.0, 0.0],
                [0.0, 1.0],
                [1.0, 1.0],
            ] {
                self.vertices.push(Vertex {
                    position: [
                        (pad + uv[0] * viewport_width as f32) / width as f32 * 2.0 - 1.0,
                        1.0 - (pad + uv[1] * viewport_height as f32) / height as f32 * 2.0,
                    ],
                    color: [(uv[0] * 255.0) as u8, (uv[1] * 255.0) as u8, 0, 255],
                });
            }
        }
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
        // New layer textures must be uploaded even when only the target changed.
        if self.scene.layers_changed || self.clear_target || layers_resized {
            for (pixmap, target) in [
                (&self.scene.layers.under, self.under.as_ref()),
                (
                    &self.scene.layers.over,
                    self.over.as_ref().map(|layer| &layer.texture),
                ),
            ] {
                if let (Some(pixmap), Some(target)) = (pixmap, target) {
                    queue.write_texture(
                        target.as_image_copy(),
                        pixmap.data(),
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(viewport_width * 4),
                            rows_per_image: Some(viewport_height),
                        },
                        target.size(),
                    );
                }
            }
        }
        if self.clear_target || self.scene.dirty.len() == self.scene.rows.len() {
            let color = rgb(self.scene.background);
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("terminal clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: color.r() as f64 / 255.0,
                            g: color.g() as f64 / 255.0,
                            b: color.b() as f64 / 255.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }
        if let Some(under) = &self.under {
            for &y in &self.scene.dirty {
                let top = y as u32 * cell_height;
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        origin: wgpu::Origin3d { x: 0, y: top, z: 0 },
                        ..under.as_image_copy()
                    },
                    wgpu::TexelCopyTextureInfo {
                        origin: wgpu::Origin3d {
                            x: padding,
                            y: top + padding,
                            z: 0,
                        },
                        ..self.texture.as_image_copy()
                    },
                    wgpu::Extent3d {
                        width: viewport_width,
                        height: cell_height,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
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
            });
            pass.set_pipeline(rectangles);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(0..background_end, 0..1);
            self.text_renderer
                .render(atlas, &self.viewport, &mut pass)
                .map_err(gpu_error)?;
            pass.set_pipeline(rectangles);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(background_end..decoration_end, 0..1);
        }
        if let Some(over) = &mut self.over {
            // Internal targets support an sRGB view, so fixed-function blending
            // decodes the destination and blends the premultiplied source linearly.
            // External textures need not declare compatible views. Only that path
            // uses a reusable intermediate and copies the repainted rows.
            if self.external_target {
                if over.intermediate.as_ref().is_none_or(|target| {
                    target.texture.width() != width || target.texture.height() != height
                }) {
                    let texture = texture(
                        device,
                        width,
                        height,
                        "terminal external image composition",
                        wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::COPY_SRC
                            | wgpu::TextureUsages::COPY_DST,
                    );
                    let view = texture.create_view(&wgpu::TextureViewDescriptor {
                        format: Some(FORMAT.add_srgb_suffix()),
                        ..Default::default()
                    });
                    over.intermediate = Some(ImageTarget { texture, view });
                }
            } else {
                over.intermediate = None;
            }
            let copy_rows = |encoder: &mut wgpu::CommandEncoder,
                             source: &wgpu::Texture,
                             destination: &wgpu::Texture| {
                for &y in &self.scene.dirty {
                    let origin = wgpu::Origin3d {
                        x: padding,
                        y: padding + y as u32 * cell_height,
                        z: 0,
                    };
                    encoder.copy_texture_to_texture(
                        wgpu::TexelCopyTextureInfo {
                            origin,
                            ..source.as_image_copy()
                        },
                        wgpu::TexelCopyTextureInfo {
                            origin,
                            ..destination.as_image_copy()
                        },
                        wgpu::Extent3d {
                            width: viewport_width,
                            height: cell_height,
                            depth_or_array_layers: 1,
                        },
                    );
                }
            };
            let view = if let Some(intermediate) = &over.intermediate {
                copy_rows(encoder, &self.texture, &intermediate.texture);
                &intermediate.view
            } else {
                self.image_view.get_or_insert_with(|| {
                    self.texture.create_view(&wgpu::TextureViewDescriptor {
                        format: Some(FORMAT.add_srgb_suffix()),
                        ..Default::default()
                    })
                })
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("terminal above-text images"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(image);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.set_bind_group(0, &over.binding, &[]);
            for &y in &self.scene.dirty {
                pass.set_scissor_rect(
                    padding,
                    padding + y as u32 * cell_height,
                    viewport_width,
                    cell_height,
                );
                pass.draw(decoration_end..self.vertices.len() as u32, 0..1);
            }
            drop(pass);
            if let Some(intermediate) = &over.intermediate {
                copy_rows(encoder, &intermediate.texture, &self.texture);
            }
        }
        self.clear_target = false;
        Ok(())
    }

    /// Encode presentation into an exact-size RGBA/BGRA Unorm or sRGB texture.
    ///
    /// The target requires RENDER_ATTACHMENT usage. This performs no readback and
    /// no submission. Submit this encoder after any encoded terminal update.
    /// sRGB targets receive a transfer-correct conversion, preserving byte colors.
    pub fn encode_present(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
    ) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        validate_texture(
            target,
            self.texture.width(),
            self.texture.height(),
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        )?;
        if !matches!(
            target.format(),
            wgpu::TextureFormat::Rgba8Unorm
                | wgpu::TextureFormat::Bgra8Unorm
                | wgpu::TextureFormat::Rgba8UnormSrgb
                | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "unsupported GPU presentation format",
            ));
        }
        if target == &self.texture {
            return Err(invalid(
                "presentation target must differ from the terminal texture",
            ));
        }
        let mut shared = self.resources.0.borrow_mut();
        let Resources {
            device,
            presentation,
            ..
        } = &mut *shared;
        let pipeline = presentation.entry(target.format()).or_insert_with(|| {
            resources::pipeline(
                device,
                include_str!("wgpu_renderer/present.wgsl"),
                target.format(),
                None,
                false,
            )
        });
        let mut bindings = self.presentation_bindings.borrow_mut();
        let binding = bindings.entry(target.format()).or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("terminal presentation binding"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&self.view),
                }],
            })
        });
        let target_view = target.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal presentation"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &*binding, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}
