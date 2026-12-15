//! Native Kitty textures. Only RGB source expansion runs on the CPU.
use super::{
    GpuMemoryUsage, GpuRenderer, Result,
    resources::{PAINT_FORMAT, texture},
};
use crate::render_core::{RenderOptions, Source, images::validate_image};
use crate::{Error, ErrorKind, FrameIdentity, ImagePlacement};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
};

mod composition;
use composition::{DamageSpans, Draw, Rect, batch_end};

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
    opaque: bool,
    binding: wgpu::BindGroup,
}

struct CachedImage {
    generation: u64,
    image: Rc<Image>,
}

impl std::ops::Deref for CachedImage {
    type Target = Image;

    fn deref(&self) -> &Image {
        &self.image
    }
}
struct Snapshot {
    texture: wgpu::Texture,
    binding: wgpu::BindGroup,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ImageKey {
    Content {
        digest: [u8; 32],
        channels: usize,
        width: u32,
        height: u32,
    },
    // The pool holds a Weak, so this address cannot be reused until removal.
    Private(*const Image),
}

impl Drop for Images {
    fn drop(&mut self) {
        self.textures.clear();
        let mut shared = self.shared.borrow_mut();
        shared.retain(|_, image| image.strong_count() != 0);
        shared.shrink_to_fit();
    }
}

type SharedImages = Rc<RefCell<HashMap<ImageKey, Weak<Image>>>>;

pub(super) struct Images {
    pipeline: wgpu::RenderPipeline,
    opaque_pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    textures: HashMap<u32, CachedImage>,
    shared: SharedImages,
    draws: Vec<Draw>,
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
    opaque_pipeline: wgpu::RenderPipeline,
    textures: SharedImages,
    sampler: wgpu::Sampler,
}

impl ImageResources {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("native Kitty image shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("images.wgsl").into()),
        });
        let attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2];
        let texture_entry = || wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let image_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Kitty source layout"),
            entries: &[
                texture_entry(),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let destination_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Kitty destination layout"),
                entries: &[texture_entry()],
            });
        let composition_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Kitty composition layout"),
            bind_group_layouts: &[Some(&image_layout), Some(&destination_layout)],
            immediate_size: 0,
        });
        let pipeline_for = |entry_point, layout| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("native Kitty images"),
                layout,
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
                    entry_point: Some(entry_point),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: PAINT_FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = pipeline_for("fs_main", Some(&composition_layout));
        let opaque_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("opaque Kitty image layout"),
            bind_group_layouts: &[Some(&image_layout)],
            immediate_size: 0,
        });
        let opaque_pipeline = pipeline_for("fs_opaque", Some(&opaque_layout));
        Self {
            pipeline,
            opaque_pipeline,
            textures: Rc::default(),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("native Kitty filtering"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
        }
    }
    pub(super) fn memory_usage(&self) -> GpuMemoryUsage {
        let textures = self.textures.borrow();
        GpuMemoryUsage {
            texture_bytes: textures
                .values()
                .filter_map(Weak::upgrade)
                .map(|image| {
                    u64::from(image.texture.width()) * u64::from(image.texture.height()) * 4
                })
                .sum(),
            cache_bytes: (textures.capacity() * std::mem::size_of::<(ImageKey, Weak<Image>)>())
                as u64,
            ..Default::default()
        }
    }

    pub(super) fn trim_caches(&self) {
        let mut textures = self.textures.borrow_mut();
        textures.retain(|_, image| image.strong_count() != 0);
        textures.shrink_to_fit();
    }
}

impl Images {
    pub(super) fn new(device: &wgpu::Device, shared: &ImageResources) -> Self {
        Self {
            pipeline: shared.pipeline.clone(),
            opaque_pipeline: shared.opaque_pipeline.clone(),
            sampler: shared.sampler.clone(),
            textures: HashMap::new(),
            shared: shared.textures.clone(),
            draws: Vec::new(),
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
                    6 * std::mem::size_of::<Vertex>()
                        + std::mem::size_of::<ImagePlacement>()
                        + std::mem::size_of::<Draw>(),
                )
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::LimitExceeded,
                        "terminal image placement limit exceeded",
                    )
                })?,
        )?;
        let placements_changed = self.identity != identity
            || self.screen != frame.image_screen
            || self.placements_generation != frame.image_placements_generation;
        let mut geometry_changed = placements_changed || self.geometry != geometry;
        if self.identity != identity || self.screen != frame.image_screen {
            self.textures.clear();
        }
        self.identity = None;
        self.storage = frame.image_storage_generation;
        self.screen = frame.image_screen;
        self.placements_generation = frame.image_placements_generation;
        if placements_changed {
            self.placements.clone_from(&frame.placements);
            self.placements.sort_by_key(|p| (p.z, p.image_id));
            let active: std::collections::HashSet<_> =
                self.placements.iter().map(|p| p.image_id).collect();
            self.textures.retain(|id, _| active.contains(id));
        }
        let mut bytes = self.placements.len()
            * (6 * std::mem::size_of::<Vertex>()
                + std::mem::size_of::<ImagePlacement>()
                + std::mem::size_of::<Draw>());
        self.shared
            .borrow_mut()
            .retain(|_, image| image.strong_count() != 0);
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
                geometry_changed |= self.textures.get(&resource.id).is_none_or(|image| {
                    image.texture.width() != resource.width
                        || image.texture.height() != resource.height
                });
                if self.textures.get(&resource.id).is_some_and(|image| {
                    image.generation == resource.generation
                        && image.texture.width() == resource.width
                        && image.texture.height() == resource.height
                }) {
                    return Ok(());
                }
                // A lone renderer cannot reuse a peer's texture. Avoid a full
                // cryptographic pass over each incoming video frame.
                let key = (Rc::strong_count(&self.shared) > 2).then(|| ImageKey::Content {
                    digest: Sha256::digest(resource.pixels).into(),
                    channels,
                    width: resource.width,
                    height: resource.height,
                });
                if let Some(image) =
                    key.and_then(|key| self.shared.borrow().get(&key).and_then(Weak::upgrade))
                {
                    self.textures.insert(
                        resource.id,
                        CachedImage {
                            generation: resource.generation,
                            image,
                        },
                    );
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
                let image = Rc::new(Image {
                    texture: target,
                    opaque: channels == 3 || resource.pixels.chunks_exact(4).all(|p| p[3] == 255),
                    binding,
                });
                let key = key.unwrap_or_else(|| ImageKey::Private(Rc::as_ptr(&image)));
                self.shared.borrow_mut().insert(key, Rc::downgrade(&image));
                self.textures.insert(
                    resource.id,
                    CachedImage {
                        generation: resource.generation,
                        image,
                    },
                );
                Ok(())
            })??;
        }
        if geometry_changed {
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
                            (p.source_y as f32 + y * p.source_height as f32)
                                / image.height() as f32,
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
        }
        if self.textures.values().all(|image| image.opaque) {
            self.snapshot = None;
        }
        if self.placements.is_empty() {
            self.snapshot = None;
            self.vertices = Vec::new();
            self.placements = Vec::new();
            self.draws = Vec::new();
            self.buffer = Self::buffer(device, 96);
        }
        self.identity = identity;
        self.geometry = geometry;
        self.limits = limits;
        Ok(true)
    }
    pub(super) fn memory_usage(&self) -> GpuMemoryUsage {
        GpuMemoryUsage {
            // Source textures belong to the shared pool, even with one renderer.
            texture_bytes: self.snapshot.as_ref().map_or(0, |s| {
                u64::from(s.texture.width()) * u64::from(s.texture.height()) * 4
            }),
            buffer_bytes: self.buffer.size(),
            cache_bytes: (self.vertices.capacity() * std::mem::size_of::<Vertex>()
                + self.placements.capacity() * std::mem::size_of::<ImagePlacement>()
                + self.draws.capacity() * std::mem::size_of::<Draw>()
                + self.textures.capacity() * std::mem::size_of::<(u32, CachedImage)>())
                as u64,
            external_texture_bytes: 0,
        }
    }
    pub(super) fn trim(&mut self, device: &wgpu::Device) {
        self.textures = HashMap::new();
        let mut shared = self.shared.borrow_mut();
        shared.retain(|_, image| image.strong_count() != 0);
        shared.shrink_to_fit();
        self.placements = Vec::new();
        self.vertices = Vec::new();
        self.draws = Vec::new();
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
        let width = self.paint_texture.width();
        let height = self.paint_texture.height();
        let options = &self.scene.options;
        let spans = DamageSpans::new(&self.scene.dirty, options.cell_height, options.padding);
        self.images.draws.clear();
        for (index, placement) in self.images.placements.iter().enumerate() {
            if placement.layer != layer.name() {
                continue;
            }
            if let Some(rect) = Rect::placement(placement, options, width, height)
                .filter(|rect| spans.clone().any(|span| rect.clip_y(span).is_some()))
            {
                self.images.draws.push(Draw {
                    index,
                    rect,
                    opaque: self.images.textures[&placement.image_id].opaque,
                });
            }
        }
        if self.images.draws.is_empty() {
            return Ok(());
        }
        if self.images.draws.iter().any(|draw| !draw.opaque)
            && self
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
                    resource: wgpu::BindingResource::TextureView(&target.create_view(
                        &wgpu::TextureViewDescriptor {
                            format: Some(PAINT_FORMAT),
                            ..Default::default()
                        },
                    )),
                }],
            });
            self.images.snapshot = Some(Snapshot {
                texture: target,
                binding,
            });
        }
        let snapshot = self.images.snapshot.as_ref();
        let mut start = 0;
        while start < self.images.draws.len() {
            let end = batch_end(&self.images.draws, start);
            let batch = &self.images.draws[start..end];
            // Each destination-dependent draw must see all earlier overlapping draws.
            // Independent placements can share snapshots and one render pass.
            for draw in batch.iter().filter(|draw| !draw.opaque) {
                for rect in spans.clone().filter_map(|span| draw.rect.clip_y(span)) {
                    let origin = wgpu::Origin3d {
                        x: rect.x0,
                        y: rect.y0,
                        z: 0,
                    };
                    encoder.copy_texture_to_texture(
                        wgpu::TexelCopyTextureInfo {
                            origin,
                            ..self.paint_texture.as_image_copy()
                        },
                        wgpu::TexelCopyTextureInfo {
                            origin,
                            ..snapshot.unwrap().texture.as_image_copy()
                        },
                        wgpu::Extent3d {
                            width: rect.x1 - rect.x0,
                            height: rect.y1 - rect.y0,
                            depth_or_array_layers: 1,
                        },
                    );
                }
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
            pass.set_vertex_buffer(0, self.images.buffer.slice(..));
            let mut previous_pipeline = None;
            let mut previous_image = None;
            for draw in batch {
                if previous_pipeline != Some(draw.opaque) {
                    pass.set_pipeline(if draw.opaque {
                        &self.images.opaque_pipeline
                    } else {
                        &self.images.pipeline
                    });
                    if !draw.opaque {
                        pass.set_bind_group(1, &snapshot.unwrap().binding, &[]);
                    }
                    previous_pipeline = Some(draw.opaque);
                }
                let placement = &self.images.placements[draw.index];
                if previous_image != Some(placement.image_id) {
                    pass.set_bind_group(0, &self.images.textures[&placement.image_id].binding, &[]);
                    previous_image = Some(placement.image_id);
                }
                for rect in spans.clone().filter_map(|span| draw.rect.clip_y(span)) {
                    pass.set_scissor_rect(rect.x0, rect.y0, rect.x1 - rect.x0, rect.y1 - rect.y0);
                    pass.draw(draw.index as u32 * 6..(draw.index as u32 + 1) * 6, 0..1);
                }
            }
            start = end;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
