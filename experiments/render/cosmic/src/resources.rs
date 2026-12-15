use glyphon::{Cache, TextAtlas};
use render_common::Result;
use std::{cell::RefCell, rc::Rc};

pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 2],
    pub color: [f32; 4],
}
pub type SharedGpu = Rc<RefCell<GpuResources>>;
pub struct GpuResources {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub cache: Cache,
    pub atlas: TextAtlas,
    pub pipeline: wgpu::RenderPipeline,
    pub image_pipeline: wgpu::RenderPipeline,
}
impl GpuResources {
    pub fn new() -> Result<Self> {
        pollster::block_on(Self::create())
    }
    async fn create() -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await?;
        let info = adapter.get_info();
        if matches!(info.device_type, wgpu::DeviceType::Cpu) {
            return Err("hardware GPU required; adapter is a CPU renderer".into());
        }
        eprintln!(
            "cosmic GPU adapter: {} ({:?}, {:?}); driver: {} {}",
            info.name, info.device_type, info.backend, info.driver, info.driver_info
        );
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await?;
        let cache = Cache::new(&device);
        let atlas =
            TextAtlas::with_color_mode(&device, &queue, &cache, FORMAT, glyphon::ColorMode::Web);
        let make_pipeline = |source: &'static str, blend| {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("terminal shader"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("terminal pipeline"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4],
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
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = make_pipeline(include_str!("rectangles.wgsl"), None);
        let image_pipeline = make_pipeline(
            include_str!("image.wgsl"),
            Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );
        Ok(Self {
            device,
            queue,
            cache,
            atlas,
            pipeline,
            image_pipeline,
        })
    }
}
pub fn texture(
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
        view_formats: &[],
    })
}
