//! Native Kitty textures. Only RGB source expansion runs on the CPU.
use super::{
    GpuMemoryUsage, GpuRenderer, Result,
    resources::{FORMAT, texture},
};
use crate::render_core::{RenderOptions, Source, images::validate_image};
use crate::{Error, ErrorKind, FrameIdentity, ImagePlacement};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Layer {
    BelowBackground,
    BelowText,
    AboveText,
}
impl Layer {
    fn name(self) -> &'static str {
        match self {
            Self::BelowBackground => "below_background",
            Self::BelowText => "below_text",
            Self::AboveText => "above_text",
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Vertex {
    position: [f32; 2],
    uv: [f32; 2],
}
struct Image {
    texture: wgpu::Texture,
    generation: u64,
    binding: wgpu::BindGroup,
}
struct Snapshot {
    texture: wgpu::Texture,
    binding: wgpu::BindGroup,
}

pub(super) struct Images {
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    textures: HashMap<u32, Image>,
    placements: Vec<ImagePlacement>,
    vertices: Vec<Vertex>,
    buffer: wgpu::Buffer,
    snapshot: Option<Snapshot>,
    identity: Option<FrameIdentity>,
    storage: u64,
    screen: u64,
    placements_generation: u64,
    geometry: (u32, u32, u32, u32, u32),
    limits: (u64, usize),
}

/// One native image pipeline per device resource pool, shared by every view.
pub(super) struct ImageResources {
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

impl ImageResources {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("native Kitty image shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("images.wgsl").into()),
        });
        let attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("native Kitty images"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &attributes,
                })],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("native Kitty filtering"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
        }
    }
}

impl Images {
    pub(super) fn new(device: &wgpu::Device, shared: &ImageResources) -> Self {
        Self {
            pipeline: shared.pipeline.clone(),
            sampler: shared.sampler.clone(),
            textures: HashMap::new(),
            placements: Vec::new(),
            vertices: Vec::new(),
            buffer: Self::buffer(device, 96),
            snapshot: None,
            identity: None,
            storage: 0,
            screen: 0,
            placements_generation: 0,
            geometry: (0, 0, 0, 0, 0),
            limits: (0, 0),
        }
    }
    fn buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kitty placement vertices"),
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }
    pub(super) fn has_layer(&self, layer: Layer) -> bool {
        self.placements.iter().any(|p| p.layer == layer.name())
    }
    pub(super) fn update(
        &mut self,
        source: &mut Source<'_>,
        options: &RenderOptions,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<bool> {
        let result = self.capture(source, options, device, queue);
        if result.is_err() {
            self.identity = None;
            self.textures.clear();
        }
        result
    }
    fn capture(
        &mut self,
        source: &mut Source<'_>,
        options: &RenderOptions,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<bool> {
        let identity = source.identity();
        let frame = source.frame()?;
        let (width, height) = options.dimensions(frame.columns, frame.rows)?;
        let geometry = (
            width,
            height,
            options.cell_width,
            options.cell_height,
            options.padding,
        );
        let limits = (options.max_pixels, options.max_svg_bytes);
        if frame
            .placements
            .iter()
            .any(|p| !matches!(p.layer, "below_background" | "below_text" | "above_text"))
        {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "unsupported terminal image layer",
            ));
        }
        if !frame.placements.is_empty() && identity.is_none() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "frame image rendering requires a session or view",
            ));
        }
        if identity.is_some()
            && self.identity == identity
            && self.storage == frame.image_storage_generation
            && self.screen == frame.image_screen
            && self.geometry == geometry
            && self.limits == limits
            && self.placements_generation == frame.image_placements_generation
        {
            return Ok(false);
        }
        options.check_bytes(
            0,
            frame
                .placements
                .len()
                .checked_mul(
                    6 * std::mem::size_of::<Vertex>() + std::mem::size_of::<ImagePlacement>(),
                )
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::LimitExceeded,
                        "terminal image placement limit exceeded",
                    )
                })?,
        )?;
        if self.identity != identity || self.screen != frame.image_screen {
            self.textures.clear();
        }
        self.identity = None;
        self.storage = frame.image_storage_generation;
        self.screen = frame.image_screen;
        self.placements_generation = frame.image_placements_generation;
        self.placements.clone_from(&frame.placements);
        self.placements.sort_by_key(|p| (p.z, p.image_id));
        let active: std::collections::HashSet<_> =
            self.placements.iter().map(|p| p.image_id).collect();
        self.textures.retain(|id, _| active.contains(id));
        let mut bytes = self.placements.len()
            * (6 * std::mem::size_of::<Vertex>() + std::mem::size_of::<ImagePlacement>());
        let mut visited = std::collections::HashSet::new();
        for placement in &self.placements {
            if !visited.insert(placement.image_id) {
                continue;
            }
            source.with_image(placement.image_id, |resource| -> Result<()> {
                let channels = validate_image(&resource, options)?;
                let allocation =
                    usize::try_from(u64::from(resource.width) * u64::from(resource.height) * 4)
                        .map_err(|_| {
                            Error::new(
                                ErrorKind::LimitExceeded,
                                "terminal image allocation exceeds byte limit",
                            )
                        })?;
                options.check_bytes(bytes, allocation)?;
                bytes += allocation;
                if resource.width > device.limits().max_texture_dimension_2d
                    || resource.height > device.limits().max_texture_dimension_2d
                {
                    return Err(Error::new(
                        ErrorKind::LimitExceeded,
                        "terminal image exceeds GPU texture limit",
                    ));
                }
                if self.textures.get(&resource.id).is_some_and(|image| {
                    image.generation == resource.generation
                        && image.texture.width() == resource.width
                        && image.texture.height() == resource.height
                }) {
                    return Ok(());
                }
                // Drop a replaced allocation before creating its successor.
                self.textures.remove(&resource.id);
                let target = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("native Kitty resource"),
                    size: wgpu::Extent3d {
                        width: resource.width,
                        height: resource.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let expanded;
                let pixels = if channels == 3 {
                    expanded = resource
                        .pixels
                        .chunks_exact(3)
                        .flat_map(|p| [p[0], p[1], p[2], 255])
                        .collect::<Vec<_>>();
                    &expanded[..]
                } else {
                    resource.pixels
                };
                queue.write_texture(
                    target.as_image_copy(),
                    pixels,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(resource.width * 4),
                        rows_per_image: Some(resource.height),
                    },
                    target.size(),
                );
                let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("native Kitty resource binding"),
                    layout: &self.pipeline.get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(
                                &target.create_view(&Default::default()),
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                });
                self.textures.insert(
                    resource.id,
                    Image {
                        texture: target,
                        generation: resource.generation,
                        binding,
                    },
                );
                Ok(())
            })??;
        }
        self.vertices.clear();
        for p in &self.placements {
            let image = &self.textures[&p.image_id].texture;
            let left = i64::from(p.column) * i64::from(options.cell_width)
                + i64::from(p.offset_x)
                + i64::from(options.padding);
            let top = i64::from(p.row) * i64::from(options.cell_height)
                + i64::from(p.offset_y)
                + i64::from(options.padding);
            for [x, y] in [
                [0.0, 0.0],
                [0.0, 1.0],
                [1.0, 0.0],
                [1.0, 0.0],
                [0.0, 1.0],
                [1.0, 1.0],
            ] {
                self.vertices.push(Vertex {
                    position: [
                        (left as f32 + x * p.width as f32) / width as f32 * 2.0 - 1.0,
                        1.0 - (top as f32 + y * p.height as f32) / height as f32 * 2.0,
                    ],
                    uv: [
                        (p.source_x as f32 + x * p.source_width as f32) / image.width() as f32,
                        (p.source_y as f32 + y * p.source_height as f32) / image.height() as f32,
                    ],
                });
            }
        }
        let data = bytemuck::cast_slice(&self.vertices);
        if data.len() as u64 > device.limits().max_buffer_size {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "terminal image vertex buffer exceeds GPU limit",
            ));
        }
        if data.len() as u64 > self.buffer.size() {
            self.buffer = Self::buffer(device, data.len() as u64);
        }
        if !data.is_empty() {
            queue.write_buffer(&self.buffer, 0, data);
        }
        if self.placements.is_empty() {
            self.snapshot = None;
            self.vertices = Vec::new();
            self.placements = Vec::new();
            self.buffer = Self::buffer(device, 96);
        }
        self.identity = identity;
        self.geometry = geometry;
        self.limits = limits;
        Ok(true)
    }
    pub(super) fn memory_usage(&self) -> GpuMemoryUsage {
        GpuMemoryUsage {
            texture_bytes: self
                .textures
                .values()
                .map(|image| {
                    u64::from(image.texture.width()) * u64::from(image.texture.height()) * 4
                })
                .sum::<u64>()
                + self.snapshot.as_ref().map_or(0, |s| {
                    u64::from(s.texture.width()) * u64::from(s.texture.height()) * 4
                }),
            buffer_bytes: self.buffer.size(),
            cache_bytes: (self.vertices.capacity() * std::mem::size_of::<Vertex>()
                + self.placements.capacity() * std::mem::size_of::<ImagePlacement>())
                as u64,
            external_texture_bytes: 0,
        }
    }
    pub(super) fn trim(&mut self, device: &wgpu::Device) {
        self.textures = HashMap::new();
        self.placements = Vec::new();
        self.vertices = Vec::new();
        self.snapshot = None;
        self.identity = None;
        self.buffer = Self::buffer(device, 96);
    }
}

impl GpuRenderer {
    pub(super) fn encode_native_images(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        layer: Layer,
    ) -> Result<()> {
        if !self.images.has_layer(layer) || self.scene.dirty.is_empty() {
            return Ok(());
        }
        let width = self.texture.width();
        let height = self.texture.height();
        if self
            .images
            .snapshot
            .as_ref()
            .is_none_or(|s| s.texture.width() != width || s.texture.height() != height)
        {
            let target = texture(
                &self.device,
                width,
                height,
                "Kitty destination snapshot",
                wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            );
            let binding = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Kitty destination binding"),
                layout: &self.images.pipeline.get_bind_group_layout(1),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &target.create_view(&Default::default()),
                    ),
                }],
            });
            self.images.snapshot = Some(Snapshot {
                texture: target,
                binding,
            });
        }
        let snapshot = self.images.snapshot.as_ref().unwrap();
        let padding = self.scene.options.padding;
        let cell_height = self.scene.options.cell_height;
        let viewport_width = width - 2 * padding;
        for (index, placement) in self
            .images
            .placements
            .iter()
            .enumerate()
            .filter(|(_, p)| p.layer == layer.name())
        {
            if placement.width == 0
                || placement.height == 0
                || placement.source_width == 0
                || placement.source_height == 0
            {
                continue;
            }
            let left = i64::from(placement.column) * i64::from(self.scene.options.cell_width)
                + i64::from(placement.offset_x);
            let top =
                i64::from(placement.row) * i64::from(cell_height) + i64::from(placement.offset_y);
            let x0 = left.clamp(0, i64::from(viewport_width)) as u32;
            let x1 = (left + i64::from(placement.width)).clamp(0, i64::from(viewport_width)) as u32;
            if x0 == x1 {
                continue;
            }
            // Copy only the affected dirty spans; each placement sees prior composition.
            for &row in &self.scene.dirty {
                let y0 = top.max(row as i64 * i64::from(cell_height));
                let y1 = (top + i64::from(placement.height))
                    .min((row as i64 + 1) * i64::from(cell_height));
                if y0 >= y1 {
                    continue;
                }
                let origin = wgpu::Origin3d {
                    x: padding + x0,
                    y: padding + y0 as u32,
                    z: 0,
                };
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        origin,
                        ..self.texture.as_image_copy()
                    },
                    wgpu::TexelCopyTextureInfo {
                        origin,
                        ..snapshot.texture.as_image_copy()
                    },
                    wgpu::Extent3d {
                        width: x1 - x0,
                        height: (y1 - y0) as u32,
                        depth_or_array_layers: 1,
                    },
                );
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("native Kitty composition"),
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
            pass.set_pipeline(&self.images.pipeline);
            pass.set_vertex_buffer(0, self.images.buffer.slice(..));
            pass.set_bind_group(0, &self.images.textures[&placement.image_id].binding, &[]);
            pass.set_bind_group(1, &snapshot.binding, &[]);
            for &row in &self.scene.dirty {
                let y0 = top.max(row as i64 * i64::from(cell_height));
                let y1 = (top + i64::from(placement.height))
                    .min((row as i64 + 1) * i64::from(cell_height));
                if y0 < y1 {
                    pass.set_scissor_rect(
                        padding + x0,
                        padding + y0 as u32,
                        x1 - x0,
                        (y1 - y0) as u32,
                    );
                    pass.draw(index as u32 * 6..(index as u32 + 1) * 6, 0..1);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
