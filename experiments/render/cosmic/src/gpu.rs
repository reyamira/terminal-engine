use crate::scene::{CELL_HEIGHT, Rectangle, Scene, baseline_offset, rgb};
use glyphon::{
    Cache, Resolution, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
};
use render_common::{Renderer, Result};
use terminal_engine::Frame;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Vertex {
    position: [f32; 2],
    color: [f32; 4],
}

pub struct GpuRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    scene: Scene,
    swash: SwashCache,
    atlas: TextAtlas,
    viewport: Viewport,
    text_renderer: TextRenderer,
    pipeline: wgpu::RenderPipeline,
    image_pipeline: wgpu::RenderPipeline,
    image_bind_group: wgpu::BindGroup,
    vertices: Vec<Vertex>,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: u64,
}

impl GpuRenderer {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        pollster::block_on(Self::create(width, height))
    }

    async fn create(width: u32, height: u32) -> Result<Self> {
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
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cosmic terminal texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let cache = Cache::new(&device);
        let mut viewport = Viewport::new(&device, &cache);
        viewport.update(&queue, Resolution { width, height });
        // The target stores display RGB bytes, like tiny-skia and the reference PNG.
        let mut atlas =
            TextAtlas::with_color_mode(&device, &queue, &cache, FORMAT, glyphon::ColorMode::Web);
        let text_renderer =
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);
        let make_pipeline = |source: &'static str| {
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
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = make_pipeline(include_str!("rectangles.wgsl"));
        let image_pipeline = make_pipeline(include_str!("image.wgsl"));
        let image = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Kitty image resource"),
            size: wgpu::Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            image.as_image_copy(),
            &render_common::KITTY,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(8),
                rows_per_image: Some(2),
            },
            wgpu::Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 1,
            },
        );
        let image_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Kitty image binding"),
            layout: &image_pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(
                    &image.create_view(&Default::default()),
                ),
            }],
        });
        let vertex_capacity = 256;
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal rectangle vertices"),
            size: vertex_capacity,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Ok(Self {
            device,
            queue,
            texture,
            view,
            width,
            height,
            scene: Scene::new(),
            swash: SwashCache::new(),
            atlas,
            viewport,
            text_renderer,
            pipeline,
            image_pipeline,
            image_bind_group,
            vertices: Vec::new(),
            vertex_buffer,
            vertex_capacity,
        })
    }

    /// The submitted terminal image, suitable for sampling or a compositor copy.
    pub fn native_texture(&self) -> &wgpu::Texture {
        &self.texture
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    pub fn texture_format(&self) -> wgpu::TextureFormat {
        FORMAT
    }

    fn append_rectangles(
        vertices: &mut Vec<Vertex>,
        rectangles: &[Rectangle],
        width: u32,
        height: u32,
    ) {
        for rect in rectangles {
            let left = rect.x / width as f32 * 2.0 - 1.0;
            let right = (rect.x + rect.width) / width as f32 * 2.0 - 1.0;
            let top = 1.0 - rect.y / height as f32 * 2.0;
            let bottom = 1.0 - (rect.y + rect.height) / height as f32 * 2.0;
            let color = rgb(rect.color);
            let color = [
                color.r() as f32 / 255.0,
                color.g() as f32 / 255.0,
                color.b() as f32 / 255.0,
                1.0,
            ];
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
    }
}

impl Renderer for GpuRenderer {
    fn draw(&mut self, frame: &Frame) -> Result<()> {
        self.scene.update(frame);
        let Scene {
            fonts,
            buffers,
            text,
            ..
        } = &mut self.scene;
        self.text_renderer.prepare(
            &self.device,
            &self.queue,
            fonts,
            &mut self.atlas,
            &self.viewport,
            text.iter().map(|text| TextArea {
                buffer: &buffers[text.buffer],
                left: text.x,
                top: text.y + baseline_offset(&buffers[text.buffer]),
                scale: 1.0,
                bounds: TextBounds {
                    left: text.x as i32,
                    top: text.y as i32,
                    right: (text.x + text.width) as i32,
                    bottom: (text.y + CELL_HEIGHT) as i32,
                },
                default_color: rgb(text.color),
                custom_glyphs: &[],
            }),
            &mut self.swash,
        )?;
        self.vertices.clear();
        Self::append_rectangles(
            &mut self.vertices,
            &self.scene.backgrounds,
            self.width,
            self.height,
        );
        let background_vertices = self.vertices.len() as u32;
        Self::append_rectangles(
            &mut self.vertices,
            &self.scene.decorations,
            self.width,
            self.height,
        );
        let decoration_end = self.vertices.len() as u32;
        for placement in &frame.placements {
            let x = placement.column as f32 * 10.0 + placement.offset_x as f32;
            let y = placement.row as f32 * 22.0 + placement.offset_y as f32;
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
                        (x + uv[0] * placement.width as f32) / self.width as f32 * 2.0 - 1.0,
                        1.0 - (y + uv[1] * placement.height as f32) / self.height as f32 * 2.0,
                    ],
                    color: [uv[0], uv[1], 0.0, 1.0],
                });
            }
        }
        let bytes = bytemuck::cast_slice(&self.vertices);
        if bytes.len() as u64 > self.vertex_capacity {
            self.vertex_capacity = (bytes.len() as u64).next_power_of_two();
            self.vertex_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("terminal rectangle vertices"),
                size: self.vertex_capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        self.queue.write_buffer(&self.vertex_buffer, 0, bytes);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let color = rgb(frame.background);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cosmic terminal render"),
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
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(0..background_vertices, 0..1);
            self.text_renderer
                .render(&self.atlas, &self.viewport, &mut pass)?;
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(background_vertices..decoration_end, 0..1);
            if !frame.placements.is_empty() {
                pass.set_pipeline(&self.image_pipeline);
                pass.set_bind_group(0, &self.image_bind_group, &[]);
                pass.draw(decoration_end..self.vertices.len() as u32, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.atlas.trim();
        Ok(())
    }

    fn rgba(&mut self) -> Result<Vec<u8>> {
        let stride = (self.width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cosmic GPU readback"),
            size: stride as u64 * self.height as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        let submission = self.queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: None,
        })?;
        receiver.recv()??;
        let mapped = buffer.slice(..).get_mapped_range()?;
        let mut rgba = Vec::with_capacity((self.width * self.height * 4) as usize);
        for row in mapped.chunks(stride as usize) {
            rgba.extend_from_slice(&row[..self.width as usize * 4]);
        }
        drop(mapped);
        buffer.unmap();
        Ok(rgba)
    }
}
