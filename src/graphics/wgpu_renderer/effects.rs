//! Trusted host postprocessing. Terminal data never becomes shader source.
use super::*;

/// A trusted WGSL postprocessing function and optional helper declarations.
///
/// Define `fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32>`.
/// Coordinates start at the top left. Input and output use premultiplied sRGB
/// code values, not linear RGB. The wrapper supplies `input_texture`,
/// `input_sampler` (linear, clamp-to-edge), and `effect` with `resolution`,
/// `time_seconds`, and `frame`. Sample neighboring pixels with
/// `textureSampleLevel(input_texture, input_sampler, uv, 0.0)`.
///
/// Only trusted host code may construct these shaders. Validation checks WGSL
/// and pipeline compatibility, not termination or resource cost. Never accept
/// shader source from terminal applications, remote sessions, or documents.
/// The host schedules renders and supplies time; shaders create no wakeups.
#[derive(Clone, Debug)]
pub struct PostprocessShader {
    pub source: String,
}

impl PostprocessShader {
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
        }
    }
}

#[derive(Default)]
pub(crate) struct EffectsState {
    pipelines: Vec<wgpu::RenderPipeline>,
    shaders: Vec<PostprocessShader>,
    layout: Option<wgpu::BindGroupLayout>,
    sampler: Option<wgpu::Sampler>,
    uniform: Option<wgpu::Buffer>,
    targets: Vec<EffectTarget>,
    background: Option<wgpu::Texture>,
    background_generation: u64,
    time: f32,
    frame: u32,
}

struct EffectTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    binding: wgpu::BindGroup,
}

impl EffectsState {
    pub(crate) fn active(&self) -> bool {
        !self.pipelines.is_empty()
    }

    pub(crate) fn memory_bytes(&self) -> u64 {
        self.targets
            .iter()
            .map(|t| u64::from(t.texture.width()) * u64::from(t.texture.height()) * 4)
            .sum::<u64>()
            + self
                .background
                .as_ref()
                .map_or(0, |t| u64::from(t.width()) * u64::from(t.height()) * 4)
            + self.uniform.as_ref().map_or(0, wgpu::Buffer::size)
    }

    pub(crate) fn memory_usage(&self) -> GpuMemoryUsage {
        let buffer_bytes = self.uniform.as_ref().map_or(0, wgpu::Buffer::size);
        GpuMemoryUsage {
            texture_bytes: self.memory_bytes() - buffer_bytes,
            buffer_bytes,
            cache_bytes: self
                .shaders
                .iter()
                .map(|s| s.source.capacity() as u64)
                .sum(),
            external_texture_bytes: 0,
        }
    }

    pub(crate) fn trim_caches(&mut self) {
        self.targets.clear();
        self.background = None;
        self.background_generation = 0;
    }
}

impl GpuRenderer {
    pub(super) async fn restore_effects_from(&mut self, previous: &Self) -> Result<()> {
        self.set_postprocess_shaders(&previous.effects.shaders)
            .await?;
        self.effects.time = previous.effects.time;
        self.effects.frame = previous.effects.frame;
        Ok(())
    }

    /// Validate and replace the shader chain without modifying a working chain
    /// on failure. An empty slice disables postprocessing and releases scratch
    /// resources. Pipelines and two ping-pong textures are reused across frames.
    ///
    /// Every active render rebuilds the complete unprocessed scene and reports
    /// full presentation damage: shaders may sample or modify any output pixel.
    /// Effects run before `native_texture()`, readback, and presentation consume
    /// output. Do not render concurrently on this device while awaiting validation.
    pub async fn set_postprocess_shaders(&mut self, shaders: &[PostprocessShader]) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        let bytes = shaders.iter().try_fold(0usize, |sum, s| {
            sum.checked_add(s.source.len())
                .ok_or_else(|| invalid("shader source size overflow"))
        })?;
        self.scene.options.check_bytes(0, bytes)?;
        if shaders.is_empty() {
            self.effects = EffectsState {
                time: self.effects.time,
                ..Default::default()
            };
            self.invalidate();
            return Ok(());
        }
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let layout = self
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("terminal effects layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: wgpu::BufferSize::new(16),
                        },
                        count: None,
                    },
                ],
            });
        let pipeline_layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("terminal effects pipeline layout"),
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
        let mut pipelines = Vec::with_capacity(shaders.len());
        for source in shaders {
            let code = format!(
                "{}\n{}",
                include_str!("shaders/effects.wgsl"),
                source.source
            );
            let module = self
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("trusted terminal effect"),
                    source: wgpu::ShaderSource::Wgsl(code.into()),
                });
            pipelines.push(
                self.device
                    .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some("trusted terminal effect"),
                        layout: Some(&pipeline_layout),
                        vertex: wgpu::VertexState {
                            module: &module,
                            entry_point: Some("vs_main"),
                            compilation_options: Default::default(),
                            buffers: &[],
                        },
                        primitive: Default::default(),
                        depth_stencil: None,
                        multisample: Default::default(),
                        fragment: Some(wgpu::FragmentState {
                            module: &module,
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
                    }),
            );
        }
        if let Some(error) = scope.pop().await {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("invalid trusted postprocessing shader: {error}"),
            ));
        }
        let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("terminal effect sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal effect uniforms"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.effects.pipelines = pipelines;
        self.effects.shaders = shaders.to_vec();
        self.effects.layout = Some(layout);
        self.effects.sampler = Some(sampler);
        self.effects.uniform = Some(uniform);
        self.effects.targets.clear();
        self.invalidate();
        Ok(())
    }

    /// Supply elapsed host time in seconds. No internal clock or timer runs.
    pub fn set_postprocess_time(&mut self, seconds: f32) -> Result<()> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(invalid(
                "postprocessing time must be finite and nonnegative",
            ));
        }
        self.effects.time = seconds;
        Ok(())
    }

    pub(crate) fn encode_background(&mut self, encoder: &mut wgpu::CommandEncoder) -> Result<()> {
        let Some(pixels) = self.scene.background_layer.pixels.as_ref() else {
            self.effects.background = None;
            return Ok(());
        };
        let resized = self
            .effects
            .background
            .as_ref()
            .is_none_or(|t| t.width() != pixels.width() || t.height() != pixels.height());
        if resized {
            self.effects.background = Some(texture(
                &self.device,
                pixels.width(),
                pixels.height(),
                "host terminal background",
                wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            ));
        }
        let target = self.effects.background.as_ref().unwrap();
        if resized || self.effects.background_generation != self.scene.background_layer.generation {
            // CPU backgrounds use sRGB-premultiplied bytes; the paint surface
            // stores linear-premultiplied values through an sRGB view.
            let mut upload = std::borrow::Cow::Borrowed(pixels.data());
            if pixels.data().chunks_exact(4).any(|pixel| pixel[3] != 255) {
                for pixel in upload.to_mut().chunks_exact_mut(4) {
                    let alpha = f32::from(pixel[3]) / 255.0;
                    for channel in &mut pixel[..3] {
                        *channel = if alpha == 0.0 {
                            0
                        } else {
                            fast_srgb8::f32_to_srgb8(
                                fast_srgb8::srgb8_to_f32(
                                    (f32::from(*channel) / alpha).round() as u8
                                ) * alpha,
                            )
                        };
                    }
                }
            }
            self.queue.write_texture(
                target.as_image_copy(),
                &upload,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pixels.width() * 4),
                    rows_per_image: Some(pixels.height()),
                },
                target.size(),
            );
            self.effects.background_generation = self.scene.background_layer.generation;
        }
        for &y in &self.scene.dirty {
            let top = y as u32 * self.scene.options.cell_height;
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    origin: wgpu::Origin3d { x: 0, y: top, z: 0 },
                    ..target.as_image_copy()
                },
                wgpu::TexelCopyTextureInfo {
                    origin: wgpu::Origin3d {
                        x: self.scene.options.padding,
                        y: top + self.scene.options.padding,
                        z: 0,
                    },
                    ..self.paint_texture.as_image_copy()
                },
                wgpu::Extent3d {
                    width: pixels.width(),
                    height: self.scene.options.cell_height,
                    depth_or_array_layers: 1,
                },
            );
        }
        Ok(())
    }

    pub(crate) fn encode_effects(&mut self, encoder: &mut wgpu::CommandEncoder) -> Result<()> {
        if !self.effects.active() {
            return Ok(());
        }
        let (width, height) = (self.texture.width(), self.texture.height());
        let state = &mut self.effects;
        if state
            .targets
            .first()
            .is_none_or(|t| t.texture.width() != width || t.texture.height() != height)
        {
            state.targets.clear();
            for _ in 0..2 {
                let texture = texture(
                    &self.device,
                    width,
                    height,
                    "terminal effect scratch",
                    TARGET_USAGE,
                );
                let view = texture.create_view(&Default::default());
                let binding = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("terminal effect input"),
                    layout: state.layout.as_ref().unwrap(),
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(
                                state.sampler.as_ref().unwrap(),
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: state.uniform.as_ref().unwrap().as_entire_binding(),
                        },
                    ],
                });
                state.targets.push(EffectTarget {
                    texture,
                    view,
                    binding,
                });
            }
        }
        let words = [
            (width as f32).to_bits(),
            (height as f32).to_bits(),
            state.time.to_bits(),
            state.frame,
        ];
        self.queue.write_buffer(
            state.uniform.as_ref().unwrap(),
            0,
            bytemuck::cast_slice(&words),
        );
        encoder.copy_texture_to_texture(
            self.texture.as_image_copy(),
            state.targets[0].texture.as_image_copy(),
            self.texture.size(),
        );
        let mut input = 0;
        for pipeline in &state.pipelines {
            let output = 1 - input;
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("trusted terminal postprocessing"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &state.targets[output].view,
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
            pass.set_bind_group(0, &state.targets[input].binding, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
            input = output;
        }
        encoder.copy_texture_to_texture(
            state.targets[input].texture.as_image_copy(),
            self.texture.as_image_copy(),
            self.texture.size(),
        );
        state.frame = state.frame.wrapping_add(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_effects_validate_retain_and_rebuild_unprocessed_pixels() -> Result<()> {
        let (device, queue) = super::super::tests::native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let mut options = RenderOptions {
            cell_width: 4,
            cell_height: 4,
            baseline: 3.0,
            padding: 0,
            show_cursor: false,
            ..Default::default()
        };
        options.appearance.background_opacity = 0.5;
        options.appearance.background_opacity_cells = true;
        let mut session = crate::Session::replay(crate::SessionOptions {
            columns: 2,
            rows: 2,
            ..Default::default()
        })?;
        session.feed(b"\x1b[?25l\x1b[44m\x1b[2J")?;
        let mut renderer = resources.renderer(options)?;
        renderer.render(&mut session)?;
        let mut readback = Readback::new(&device, 8, 8)?;
        let baseline = readback.read(&device, &queue, renderer.native_texture())?;
        let invert = PostprocessShader::new(
            "fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> { return vec4<f32>(color.a - color.rgb, color.a); }",
        );
        pollster::block_on(renderer.set_postprocess_shaders(&[invert]))?;
        renderer.render(&mut session)?;
        let once = readback.read(&device, &queue, renderer.native_texture())?;
        assert!(once.iter().zip(&baseline).any(|(a, b)| a != b));
        for (before, after) in baseline.chunks_exact(4).zip(once.chunks_exact(4)) {
            assert!((1..255).contains(&before[3]));
            assert_eq!(after[3], before[3]);
            for (a, b) in before[..3].iter().zip(&after[..3]) {
                assert!(b.abs_diff(before[3] - a) <= 1);
                assert!(*b <= after[3]);
            }
        }
        let allocated = renderer.effects.memory_bytes();
        renderer.render(&mut session)?;
        assert_eq!(
            readback.read(&device, &queue, renderer.native_texture())?,
            once
        );
        assert_eq!(renderer.effects.memory_bytes(), allocated);
        assert!(
            pollster::block_on(
                renderer.set_postprocess_shaders(&[PostprocessShader::new("invalid wgsl")])
            )
            .is_err()
        );
        renderer.render(&mut session)?;
        assert_eq!(
            readback.read(&device, &queue, renderer.native_texture())?,
            once
        );
        let chain = [
            PostprocessShader::new(
                "fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> { return vec4<f32>(0.125, 0.25, 0.375, 0.5); }",
            ),
            PostprocessShader::new(
                "fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> { return vec4<f32>(color.b, color.r, color.g, color.a); }",
            ),
        ];
        pollster::block_on(renderer.set_postprocess_shaders(&chain))?;
        let external = texture(&device, 8, 8, "effect external output", TARGET_USAGE);
        renderer.set_target(external.clone())?;
        renderer.render(&mut session)?;
        assert_eq!(renderer.native_texture(), &external);
        let chained = readback.read(&device, &queue, &external)?;
        assert!(chained.chunks_exact(4).all(|p| {
            p.iter()
                .zip([96u8, 32, 64, 128])
                .all(|(a, b)| a.abs_diff(b) <= 1)
        }));
        pollster::block_on(renderer.set_postprocess_shaders(&[]))?;
        renderer.render(&mut session)?;
        assert_eq!(
            readback.read(&device, &queue, renderer.native_texture())?,
            baseline
        );
        Ok(())
    }

    #[cfg(feature = "render-cpu")]
    #[test]
    fn hardware_background_matches_cpu_and_reuses_uploaded_base() -> Result<()> {
        let (device, queue) = super::super::tests::native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let image = crate::render_core::BackgroundImage::new(
            2,
            1,
            vec![240, 30, 10, 255, 10, 30, 240, 128],
        )?;
        let options = RenderOptions {
            cell_width: 4,
            cell_height: 4,
            baseline: 3.0,
            padding: 0,
            show_cursor: false,
            background_image: Some(image),
            ..Default::default()
        };
        let mut session = crate::Session::replay(crate::SessionOptions {
            columns: 2,
            rows: 2,
            ..Default::default()
        })?;
        session.feed(b"\x1b[?25l")?;
        let cpu = crate::headless::Renderer::new(options.clone())?;
        let mut gpu = resources.renderer(options)?;
        let expected = cpu.render_session(&mut session)?;
        gpu.render(&mut session)?;
        let mut readback = Readback::new(&device, 8, 8)?;
        assert_eq!(
            readback.read(&device, &queue, gpu.native_texture())?,
            expected.rgba()
        );
        let uploaded = gpu.effects.background.as_ref().unwrap().clone();
        gpu.render(&mut session)?;
        assert_eq!(gpu.effects.background.as_ref(), Some(&uploaded));
        assert_eq!(
            readback.read(&device, &queue, gpu.native_texture())?,
            expected.rgba()
        );
        Ok(())
    }
}
