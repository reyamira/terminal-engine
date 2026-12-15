use super::{Result, invalid};
use crate::render_core::{RenderOptions, SharedText, TextResources};
use glyphon::{Cache, TextAtlas};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

pub(super) const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Vertex {
    pub position: [f32; 2],
    pub color: [f32; 4],
}

pub(super) struct Resources {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub cache: Cache,
    pub text_groups: Vec<(RenderOptions, Rc<RefCell<TextGroup>>)>,
    pub rectangles: wgpu::RenderPipeline,
    pub image: wgpu::RenderPipeline,
    pub presentation: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

pub(super) struct TextGroup {
    pub text: SharedText,
    pub atlas: TextAtlas,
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
    pub fn text_group(&mut self, options: &RenderOptions) -> Result<Rc<RefCell<TextGroup>>> {
        if let Some((_, group)) = self
            .text_groups
            .iter()
            .find(|(key, _)| same_text_options(key, options))
        {
            return Ok(group.clone());
        }
        let group = Rc::new(RefCell::new(TextGroup {
            text: Rc::new(RefCell::new(TextResources::new(options)?)),
            atlas: TextAtlas::with_color_mode(
                &self.device,
                &self.queue,
                &self.cache,
                FORMAT,
                glyphon::ColorMode::Web,
            ),
        }));
        self.text_groups.push((options.clone(), group.clone()));
        Ok(group)
    }
}

/// Device-local pipelines, glyph atlas and caches shared by terminal renderers.
///
/// The application creates and owns the device and queue. Their cloned handles
/// remain alive until the last resource pool or renderer is dropped.
#[derive(Clone)]
pub struct GpuResources(pub(super) Rc<RefCell<Resources>>);

impl GpuResources {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let cache = Cache::new(device);
        Self(Rc::new(RefCell::new(Resources {
            device: device.clone(),
            queue: queue.clone(),
            cache,
            text_groups: Vec::new(),
            rectangles: pipeline(device, include_str!("rectangles.wgsl"), FORMAT, None, true),
            image: pipeline(
                device,
                include_str!("image.wgsl"),
                FORMAT,
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                true,
            ),
            presentation: HashMap::new(),
        })))
    }

    pub fn renderer(&self, options: super::RenderOptions) -> Result<super::GpuRenderer> {
        super::GpuRenderer::new(self, options)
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
    let attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4];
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
        view_formats: &[],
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
