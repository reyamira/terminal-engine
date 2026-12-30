use super::{Result, invalid};
use crate::render_core::{RenderOptions, SharedText, TextResources};
use glyphon::{Cache, TextAtlas};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    sync::{Arc, Mutex, OnceLock},
};

pub(super) const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub(super) const PAINT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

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
    pub text_groups: Vec<(RenderOptions, Vec<Arc<Vec<u8>>>, Weak<RefCell<TextGroup>>)>,
    pub rectangles: wgpu::RenderPipeline,
    pub resolve: wgpu::RenderPipeline,
    pub coverage: OnceCell<super::coverage::CoveragePipelines>,
    pub native_images: super::images::ImageResources,
    pub presentation:
        HashMap<(wgpu::TextureFormat, super::present::PresentationKind), wgpu::RenderPipeline>,
    pub loss: DeviceLossNotifier,
    pub active_batch: Option<u64>,
    pub managed_allocations: Vec<Weak<Cell<super::managed::Allocation>>>,
    next_batch: u64,
}

pub(super) struct TextGroup {
    pub text: SharedText,
    pub atlas: TextAtlas,
    prepared_batch: Option<u64>,
    pub cache_trimmed: bool,
}

fn same_text_options(a: &RenderOptions, b: &RenderOptions) -> bool {
    a.font_family == b.font_family
        && a.typography == b.typography
        && a.font_size == b.font_size
        && a.cell_width == b.cell_width
        && a.cell_height == b.cell_height
        && a.baseline == b.baseline
        && a.load_system_fonts == b.load_system_fonts
        && a.max_svg_bytes == b.max_svg_bytes
}

impl Resources {
    pub fn prepare_atlas(&self, group: &mut TextGroup) {
        group.cache_trimmed = false;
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
        let fonts = options
            .font_files
            .iter()
            .map(|path| std::fs::read(path).map(Arc::new))
            .collect::<std::io::Result<_>>()?;
        self.text_group_with_fonts(options, fonts)
    }

    pub fn text_group_with_fonts(
        &mut self,
        options: &RenderOptions,
        fonts: Vec<Arc<Vec<u8>>>,
    ) -> Result<Rc<RefCell<TextGroup>>> {
        self.text_groups
            .retain(|(_, _, group)| group.strong_count() != 0);
        // Compare bytes, not paths: recovery also uses the original loaded bytes.
        if let Some(group) = self
            .text_groups
            .iter()
            .find(|(key, bytes, _)| same_text_options(key, options) && *bytes == fonts)
            .and_then(|(_, _, group)| group.upgrade())
        {
            return Ok(group);
        }
        let group = Rc::new(RefCell::new(TextGroup {
            text: Rc::new(RefCell::new(TextResources::new_with_fonts(
                options,
                fonts.clone(),
            )?)),
            prepared_batch: None,
            cache_trimmed: true,
            atlas: TextAtlas::with_color_mode(
                &self.device,
                &self.queue,
                &self.cache,
                PAINT_FORMAT,
                glyphon::ColorMode::Accurate,
            ),
        }));
        let mut key = options.clone();
        key.background_image = None;
        key.font_files.clear();
        self.text_groups.push((key, fonts, Rc::downgrade(&group)));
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
pub struct DeviceLossNotifier(Arc<DeviceLossState>);

#[derive(Default)]
struct DeviceLossState {
    error: OnceLock<crate::Error>,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl DeviceLossNotifier {
    pub fn notify(&self, reason: wgpu::DeviceLostReason, message: impl Into<String>) {
        if self
            .0
            .error
            .set(crate::Error::new(
                crate::ErrorKind::DeviceLost,
                format!("portable GPU device lost ({reason:?}): {}", message.into()),
            ))
            .is_ok()
        {
            let wake = self
                .0
                .wake
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(wake) = wake {
                wake();
            }
        }
    }

    /// Wake the host event loop on loss. Registration after loss wakes it too.
    /// Publish recovery requests before waking; callbacks must not block.
    pub fn set_wake_callback(&self, callback: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.0.wake.lock().unwrap_or_else(|e| e.into_inner()) = callback.clone();
        if self.0.error.get().is_some() {
            if let Some(wake) = callback {
                wake();
            }
        }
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
                include_str!("shaders/rectangles.wgsl"),
                PAINT_FORMAT,
                Some(wgpu::BlendState::ALPHA_BLENDING),
                true,
            ),
            resolve: pipeline(
                device,
                include_str!("shaders/resolve.wgsl"),
                FORMAT,
                None,
                false,
            ),
            coverage: OnceCell::new(),
            native_images: super::images::ImageResources::new(device),
            presentation: HashMap::new(),
            loss: DeviceLossNotifier::default(),
            managed_allocations: Vec::new(),
            active_batch: None,
            next_batch: 0,
        })))
    }

    pub fn renderer(&self, options: super::RenderOptions) -> Result<super::GpuRenderer> {
        super::GpuRenderer::new(self, options)
    }

    /// Use in-memory font files, for hosts without a file system. These replace
    /// `font_files`; combine them with `load_system_fonts: false` in a browser.
    pub fn renderer_with_fonts(
        &self,
        options: super::RenderOptions,
        fonts: Vec<Arc<Vec<u8>>>,
    ) -> Result<super::GpuRenderer> {
        super::GpuRenderer::new_with_fonts(self, options, Some(fonts))
    }

    /// The first reported device loss, shared by all renderers in this pool.
    /// Without callback installation or forwarding, loss cannot be observed here.
    pub fn device_loss(&self) -> Option<crate::Error> {
        self.0.borrow().loss.0.error.get().cloned()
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
    pipeline_entry(
        device,
        source,
        format,
        blend,
        vertices,
        if !vertices && format.has_srgb_suffix() {
            "fs_srgb"
        } else {
            "fs_main"
        },
    )
}

pub(super) fn pipeline_entry(
    device: &wgpu::Device,
    source: &'static str,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    vertices: bool,
    fragment: &'static str,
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
            entry_point: Some(fragment),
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
        texture_binding_view_dimension: None,
        format: FORMAT,
        usage,
        view_formats: if usage.intersects(
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ) {
            &[PAINT_FORMAT]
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn text_pool_shares_output_limits_but_not_cache_limits() {
        let options = RenderOptions::default();
        let mut other = options.clone();
        other.max_pixels = options.max_pixels.saturating_add(1);
        assert!(same_text_options(&options, &other));
        other.max_svg_bytes = options.max_svg_bytes.saturating_add(1);
        assert!(!same_text_options(&options, &other));
    }

    #[test]
    fn loss_notification_wakes_once_and_late_registration_observes_loss() {
        let notifier = DeviceLossNotifier::default();
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        notifier.set_wake_callback(Some(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        })));
        notifier.notify(wgpu::DeviceLostReason::Unknown, "first");
        notifier.notify(wgpu::DeviceLostReason::Destroyed, "second");
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        let count = wakes.clone();
        notifier.set_wake_callback(Some(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        })));
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn shared_font_identity_uses_bytes_not_paths() -> Result<()> {
        let (device, queue) = super::super::tests::native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let seed = resources.renderer(RenderOptions::default())?;
        let bytes = {
            let group = seed.text_group.borrow();
            let text = group.text.borrow();
            let face = text.fonts.db().faces().next().unwrap();
            text.fonts
                .db()
                .with_face_data(face.id, |bytes, _| bytes.to_vec())
                .unwrap()
        };
        drop(seed);
        let first_file = tempfile::NamedTempFile::new()?;
        let second_file = tempfile::NamedTempFile::new()?;
        std::fs::write(first_file.path(), &bytes)?;
        std::fs::write(second_file.path(), &bytes)?;
        let mut options = RenderOptions {
            load_system_fonts: false,
            font_files: vec![first_file.path().to_owned()],
            ..Default::default()
        };
        let first = resources.renderer(options.clone())?;
        options.font_files = vec![second_file.path().to_owned()];
        let second = resources.renderer(options.clone())?;
        assert!(Rc::ptr_eq(&first.text_group, &second.text_group));
        std::fs::write(second_file.path(), b"not a font")?;
        assert!(resources.renderer(options).is_err());
        drop(first);
        drop(second);
        assert!(resources.0.borrow().text_groups.is_empty());
        Ok(())
    }
}
