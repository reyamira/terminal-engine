use super::{Result, invalid};
use crate::render_core::{RenderOptions, SharedText, TextResources};
use glyphon::{Cache, TextAtlas};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
    sync::{Arc, OnceLock},
};

pub(super) const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Vertex {
    pub position: [f32; 2],
    pub color: [u8; 4],
}

pub(super) struct Resources {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub cache: Cache,
    pub text_groups: Vec<(RenderOptions, Weak<RefCell<TextGroup>>)>,
    pub rectangles: wgpu::RenderPipeline,
    pub image: wgpu::RenderPipeline,
    pub image_sampler: wgpu::Sampler,
    pub presentation: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    pub loss: DeviceLossNotifier,
    pub active_batch: Option<u64>,
    next_batch: u64,
}

pub(super) struct TextGroup {
    pub text: SharedText,
    pub atlas: TextAtlas,
    prepared_batch: Option<u64>,
}

fn same_text_options(a: &RenderOptions, b: &RenderOptions) -> bool {
    a.font_family == b.font_family
        && a.font_size == b.font_size
        && a.cell_width == b.cell_width
        && a.cell_height == b.cell_height
        && a.baseline == b.baseline
        && a.load_system_fonts == b.load_system_fonts
        && a.font_files == b.font_files
        && a.max_pixels == b.max_pixels
        && a.max_svg_bytes == b.max_svg_bytes
}

impl Resources {
    pub fn prepare_atlas(&self, group: &mut TextGroup) {
        if self.active_batch.is_none() || group.prepared_batch != self.active_batch {
            group.atlas.trim();
            group.prepared_batch = self.active_batch;
        }
    }

    pub fn begin_batch(&mut self) -> Result<u64> {
        if self.active_batch.is_some() {
            return Err(invalid("a GPU batch already owns this resource pool"));
        }
        let batch = self.next_batch.checked_add(1).ok_or_else(|| {
            crate::Error::new(
                crate::ErrorKind::LimitExceeded,
                "GPU batch identifier overflow",
            )
        })?;
        self.next_batch = batch;
        self.active_batch = Some(batch);
        Ok(batch)
    }

    pub fn text_group(&mut self, options: &RenderOptions) -> Result<Rc<RefCell<TextGroup>>> {
        self.text_groups
            .retain(|(_, group)| group.strong_count() != 0);
        if let Some(group) = self
            .text_groups
            .iter()
            .find(|(key, _)| same_text_options(key, options))
            .and_then(|(_, group)| group.upgrade())
        {
            return Ok(group);
        }
        let group = Rc::new(RefCell::new(TextGroup {
            text: Rc::new(RefCell::new(TextResources::new(options)?)),
            prepared_batch: None,
            atlas: TextAtlas::with_color_mode(
                &self.device,
                &self.queue,
                &self.cache,
                FORMAT,
                glyphon::ColorMode::Web,
            ),
        }));
        self.text_groups
            .push((options.clone(), Rc::downgrade(&group)));
        Ok(group)
    }
}

/// Device-local pipelines, glyph atlas and caches shared by terminal renderers.
///
/// The application creates and owns the device and queue. Their cloned handles
/// remain alive until the last resource pool or renderer is dropped.
///
/// Construction preserves the application's device-loss callback. Either opt in
/// with [`Self::install_device_lost_callback`] or forward the application's
/// callback through [`Self::device_loss_notifier`] to enable loss recovery.
#[derive(Clone)]
pub struct GpuResources(pub(super) Rc<RefCell<Resources>>);

/// A thread-safe handle for forwarding the application's device-loss callback.
/// All renderers sharing its resource pool observe the first loss notification.
#[derive(Clone, Default)]
pub struct DeviceLossNotifier(Arc<OnceLock<crate::Error>>);

impl DeviceLossNotifier {
    pub fn notify(&self, reason: wgpu::DeviceLostReason, message: impl Into<String>) {
        let _ = self.0.set(crate::Error::new(
            crate::ErrorKind::Native,
            format!("portable GPU device lost ({reason:?}): {}", message.into()),
        ));
    }
}

impl GpuResources {
    pub(super) fn ensure_unbatched(&self) -> Result<()> {
        if self.0.borrow().active_batch.is_some() {
            return Err(invalid(
                "submit or drop the GPU batch before using this resource pool",
            ));
        }
        Ok(())
    }

    /// A starting descriptor for memory-efficient terminal devices.
    ///
    /// This only selects wgpu's supported memory-usage hint. Applications can
    /// change the descriptor's features, limits and labels before requesting a
    /// device. Adapter selection remains entirely application-owned.
    pub fn recommended_device_descriptor() -> wgpu::DeviceDescriptor<'static> {
        wgpu::DeviceDescriptor {
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }
    }

    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let cache = Cache::new(device);
        Self(Rc::new(RefCell::new(Resources {
            device: device.clone(),
            queue: queue.clone(),
            cache,
            text_groups: Vec::new(),
            rectangles: pipeline(
                device,
                include_str!("rectangles.wgsl"),
                FORMAT,
                Some(wgpu::BlendState::ALPHA_BLENDING),
                true,
            ),
            image: pipeline(
                device,
                include_str!("image.wgsl"),
                FORMAT.add_srgb_suffix(),
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                true,
            ),
            image_sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("terminal image sampler"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            presentation: HashMap::new(),
            loss: DeviceLossNotifier::default(),
            active_batch: None,
            next_batch: 0,
        })))
    }

    pub fn renderer(&self, options: super::RenderOptions) -> Result<super::GpuRenderer> {
        super::GpuRenderer::new(self, options)
    }

    /// The first reported device loss, shared by all renderers in this pool.
    /// Without callback installation or forwarding, loss cannot be observed here.
    pub fn device_loss(&self) -> Option<crate::Error> {
        self.0.borrow().loss.0.get().cloned()
    }

    /// Capture this `Send + Sync` handle in the application's existing callback.
    /// Notify every resource pool that uses the affected device.
    pub fn device_loss_notifier(&self) -> DeviceLossNotifier {
        self.0.borrow().loss.clone()
    }

    /// Install wgpu's single device-loss callback, replacing any previous callback.
    ///
    /// Use once per device, then clone this pool for all renderers. Applications
    /// with an existing callback must forward to `device_loss_notifier` instead.
    /// Drive the device's event loop/polling as required by the wgpu backend.
    pub fn install_device_lost_callback(&self) {
        let shared = self.0.borrow();
        let notifier = shared.loss.clone();
        shared
            .device
            .set_device_lost_callback(move |reason, message| {
                notifier.notify(reason, message);
            });
    }
}

pub(super) fn pipeline(
    device: &wgpu::Device,
    source: &'static str,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    vertices: bool,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("terminal shader"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Unorm8x4];
    let buffers = [Some(wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &attributes,
    })];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("terminal pipeline"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: if vertices { &buffers } else { &[] },
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some(if !vertices && format.is_srgb() {
                "fs_srgb"
            } else {
                "fs_main"
            }),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

pub(super) fn texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    label: &'static str,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage,
        view_formats: if usage.intersects(
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ) {
            &[wgpu::TextureFormat::Rgba8UnormSrgb]
        } else {
            &[]
        },
    })
}

pub(super) fn validate_texture(
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    usage: wgpu::TextureUsages,
) -> Result<()> {
    if texture.dimension() != wgpu::TextureDimension::D2
        || texture.depth_or_array_layers() != 1
        || texture.sample_count() != 1
        || texture.width() != width
        || texture.height() != height
    {
        return Err(invalid(
            "GPU target must be a single-sample 2D texture with the exact rendered dimensions",
        ));
    }
    if !texture.usage().contains(usage) {
        return Err(invalid("GPU texture lacks the required usage flags"));
    }
    Ok(())
}
