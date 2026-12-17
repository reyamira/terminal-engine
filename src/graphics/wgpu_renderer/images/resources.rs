use super::{ImageResources, PAINT_FORMAT, Vertex};
use std::rc::Rc;

impl ImageResources {
    pub(in super::super) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("native Kitty image shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/images.wgsl").into()),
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
}
