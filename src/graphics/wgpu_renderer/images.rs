//! Native Kitty textures. Only RGB source expansion runs on the CPU.
use super::{
    GpuMemoryUsage, GpuRenderer, Result,
    resources::{PAINT_FORMAT, texture},
};
use crate::render_core::{
    RenderOptions, Source, SourceIdentity,
    images::{compare_placements, has_layer, placement_origin, validate_layers},
};
use crate::{Error, ErrorKind, ImagePlacement};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
};

mod composition;
mod drawing;
mod residency;
mod resources;
mod upload;
use composition::{DamageSpans, Draw, Rect, batch_end};

pub(super) use crate::render_core::images::Layer;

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
    identity: Option<SourceIdentity>,
    storage: u64,
    screen: u64,
    placements_generation: u64,
    geometry: (u32, u32, u32, u32, u32),
    limits: (u64, usize),
    pub(super) performance: Rc<super::performance::Performance>,
}

/// One native image pipeline per device resource pool, shared by every view.
pub(super) struct ImageResources {
    pipeline: wgpu::RenderPipeline,
    opaque_pipeline: wgpu::RenderPipeline,
    textures: SharedImages,
    sampler: wgpu::Sampler,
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
            performance: Rc::default(),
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
        has_layer(&self.placements, layer)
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
        let identity = source.cache_identity();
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
        validate_layers(&frame.placements)?;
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
            self.placements.sort_by(compare_placements);
            let active: std::collections::HashSet<_> =
                self.placements.iter().map(|p| p.image_id).collect();
            self.textures.retain(|id, _| active.contains(id));
        }
        let bytes = self.placements.len()
            * (6 * std::mem::size_of::<Vertex>()
                + std::mem::size_of::<ImagePlacement>()
                + std::mem::size_of::<Draw>());
        geometry_changed |= self.update_textures(source, options, device, queue, bytes)?;
        if geometry_changed {
            self.vertices.clear();
            for p in &self.placements {
                let image = &self.textures[&p.image_id].texture;
                let (left, top) = placement_origin(
                    p,
                    (options.cell_width, options.cell_height),
                    options.padding,
                );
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

    pub(super) fn evict_snapshot(&mut self) {
        if let Some(snapshot) = self.snapshot.take() {
            snapshot.texture.destroy();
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

#[cfg(test)]
mod tests;
