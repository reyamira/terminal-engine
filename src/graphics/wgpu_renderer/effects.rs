//! Trusted host postprocessing. Terminal data never becomes shader source.
use super::*;

/// A trusted WGSL postprocessing function and optional helper declarations.
///
/// Define `fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32>`.
/// Coordinates start at the top left. Input and output use premultiplied sRGB
/// code values, not linear RGB. The wrapper supplies `input_texture`,
/// `input_sampler` (linear, clamp-to-edge), and `effect`. Its original fields
/// `resolution`, `time_seconds`, and `frame` retain their names and types.
/// Additional fields are `viewport_origin`, `viewport_size`, and `cell_size`
/// in output pixels, `grid_size` in cells, `delta_seconds`, and `focused`
/// (one when the host view has focus, zero otherwise).
/// Sample neighboring pixels with
/// `textureSampleLevel(input_texture, input_sampler, uv, 0.0)`.
///
/// Only trusted host code may construct these shaders. Validation checks WGSL
/// and pipeline compatibility, not termination or resource cost. Never accept
/// shader source from terminal applications, remote sessions, or documents.
/// The host schedules renders and supplies time; shaders create no wakeups.
///
/// `frame` counts processed frames across shader changes, wrapping at `u32::MAX`.
/// `delta_seconds` measures supplied time since the preceding processed frame.
/// It is zero on the first frame, after disabling effects, or when time moves
/// backward. Focus never changes the supplied time or schedules rendering.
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

const EFFECT_UNIFORM_BYTES: u64 = 64;

/// A compiled shader chain that is ready to install on its device.
pub struct PreparedPostprocess {
    device: wgpu::Device,
    pipelines: Vec<wgpu::RenderPipeline>,
    shaders: Vec<PostprocessShader>,
    resources: Option<(wgpu::BindGroupLayout, wgpu::Sampler, wgpu::Buffer)>,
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
    previous_time: Option<f32>,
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
        for target in self.targets.drain(..) {
            target.texture.destroy();
        }
        if let Some(background) = self.background.take() {
            background.destroy();
        }
        self.background_generation = 0;
    }

    pub(super) fn keep_clock(&mut self, previous: &Self) {
        self.time = previous.time;
        self.frame = previous.frame;
        self.previous_time = previous.previous_time;
    }
}

impl GpuRenderer {
    pub(super) async fn restore_effects_from(&mut self, previous: &Self) -> Result<()> {
        self.set_postprocess_shaders(&previous.effects.shaders)
            .await?;
        self.effects.keep_clock(&previous.effects);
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
        let prepared = self.prepare_postprocess_shaders(shaders)?.await?;
        self.install_postprocess(prepared)
    }

    /// The installed shader chain, for example to rebuild it on another device.
    pub fn postprocess_shaders(&self) -> &[PostprocessShader] {
        &self.effects.shaders
    }

    /// Install a compiled chain. It must come from this renderer's current device.
    pub fn install_postprocess(&mut self, prepared: PreparedPostprocess) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        if prepared.device != self.device {
            return Err(invalid(
                "prepared postprocessing belongs to a different GPU device",
            ));
        }
        self.effects.pipelines = prepared.pipelines;
        self.effects.shaders = prepared.shaders;
        self.effects.targets.clear();
        if let Some((layout, sampler, uniform)) = prepared.resources {
            self.effects.layout = Some(layout);
            self.effects.sampler = Some(sampler);
            self.effects.uniform = Some(uniform);
        } else {
            self.effects.layout = None;
            self.effects.sampler = None;
            self.effects.uniform = None;
            self.effects.previous_time = None;
        }
        self.invalidate();
        Ok(())
    }

    /// Compile a chain without borrowing the renderer while validation runs.
    ///
    /// Rendering can continue with the installed chain until
    /// [`Self::install_postprocess`]. The error scope closes before this returns, so
    /// other work on the device is never attributed to these shaders.
    pub fn prepare_postprocess_shaders(
        &self,
        shaders: &[PostprocessShader],
    ) -> Result<impl Future<Output = Result<PreparedPostprocess>> + use<>> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        let bytes = shaders.iter().try_fold(0usize, |sum, s| {
            sum.checked_add(s.source.len())
                .ok_or_else(|| invalid("shader source size overflow"))
        })?;
        self.scene.options.check_bytes(0, bytes)?;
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
                            min_binding_size: wgpu::BufferSize::new(EFFECT_UNIFORM_BYTES),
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
        let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("terminal effect sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal effect uniforms"),
            size: EFFECT_UNIFORM_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let validation = scope.pop();
        let prepared = PreparedPostprocess {
            device: self.device.clone(),
            resources: (!pipelines.is_empty()).then_some((layout, sampler, uniform)),
            pipelines,
            shaders: shaders.to_vec(),
        };
        Ok(async move {
            match validation.await {
                Some(error) => Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("invalid trusted postprocessing shader: {error}"),
                )),
                None => Ok(prepared),
            }
        })
    }

    /// Supply elapsed host time in seconds. No internal clock or timer runs.
    /// The host decides whether to advance time when its view loses focus.
    /// Moving time backward starts a new interval with zero `delta_seconds`.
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
        let padding = self.scene.options.padding;
        let viewport_width = width - padding * 2;
        let viewport_height = height - padding * 2;
        let cell_width = self.scene.options.cell_width;
        let cell_height = self.scene.options.cell_height;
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
            (padding as f32).to_bits(),
            (padding as f32).to_bits(),
            (viewport_width as f32).to_bits(),
            (viewport_height as f32).to_bits(),
            (cell_width as f32).to_bits(),
            (cell_height as f32).to_bits(),
            viewport_width / cell_width,
            viewport_height / cell_height,
            state
                .previous_time
                .map_or(0.0, |previous| (state.time - previous).max(0.0))
                .to_bits(),
            u32::from(self.scene.cursor_policy.focused()),
            0,
            0,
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
        state.previous_time = Some(state.time);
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

    #[test]
    fn hardware_effect_uniforms_follow_host_focus_time_and_recovery() -> Result<()> {
        let (device, queue) = super::super::tests::native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let mut renderer = resources.renderer(RenderOptions {
            cell_width: 4,
            cell_height: 6,
            baseline: 5.0,
            padding: 2,
            show_cursor: false,
            ..Default::default()
        })?;
        let mut session = crate::Session::replay(crate::SessionOptions {
            columns: 2,
            rows: 3,
            ..Default::default()
        })?;
        let shader = PostprocessShader::new(
            r#"fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> {
                if any(effect.resolution != vec2<f32>(12.0, 22.0)) ||
                   any(effect.viewport_origin != vec2<f32>(2.0)) ||
                   any(effect.viewport_size != vec2<f32>(8.0, 18.0)) ||
                   any(effect.cell_size != vec2<f32>(4.0, 6.0)) ||
                   any(effect.grid_size != vec2<u32>(2u, 3u)) {
                    return vec4<f32>(1.0, 0.0, 0.0, 1.0);
                }
                return vec4<f32>(effect.delta_seconds, f32(effect.frame) / 255.0,
                                 f32(effect.focused), 1.0);
            }"#,
        );
        pollster::block_on(renderer.set_postprocess_shaders(std::slice::from_ref(&shader)))?;
        let mut readback = Readback::new(&device, 12, 22)?;
        for (time, focused, expected) in [
            (2.0, true, [0, 0, 255, 255]),
            (2.5, false, [128, 1, 0, 255]),
            (1.0, false, [0, 2, 0, 255]),
        ] {
            renderer.set_focused(focused);
            renderer.set_postprocess_time(time)?;
            renderer.render(&mut session)?;
            assert!(
                readback
                    .read(&device, &queue, renderer.native_texture())?
                    .chunks_exact(4)
                    .all(|pixel| pixel == expected)
            );
        }
        assert!(renderer.set_postprocess_time(f32::NAN).is_err());
        assert!(renderer.set_postprocess_time(-1.0).is_err());
        pollster::block_on(renderer.set_postprocess_shaders(&[]))?;
        pollster::block_on(renderer.set_postprocess_shaders(&[shader]))?;
        renderer.render(&mut session)?;
        assert!(
            readback
                .read(&device, &queue, renderer.native_texture())?
                .chunks_exact(4)
                .all(|pixel| pixel == [0, 3, 0, 255])
        );
        pollster::block_on(renderer.recover(&resources))?;
        renderer.set_postprocess_time(1.25)?;
        renderer.render(&mut session)?;
        assert!(
            readback
                .read(&device, &queue, renderer.native_texture())?
                .chunks_exact(4)
                .all(|pixel| pixel == [64, 4, 0, 255])
        );
        Ok(())
    }

    #[cfg(feature = "render-cpu")]
    #[test]
    fn hardware_background_stacking_transparency_and_resize_match_cpu() -> Result<()> {
        use crate::render_core::{BackgroundFit, BackgroundImage, BackgroundRepeat};
        use base64::{Engine, engine::general_purpose::STANDARD};

        let (device, queue) = super::super::tests::native_device()?;
        let resources = GpuResources::new(&device, &queue);
        for (fit, repeat, opacity, background_opacity) in [
            (BackgroundFit::Cover, BackgroundRepeat::None, 1.0, 0.0),
            (
                BackgroundFit::Contain,
                BackgroundRepeat::Horizontal,
                0.5,
                0.5,
            ),
            (BackgroundFit::Stretch, BackgroundRepeat::Vertical, 0.0, 1.0),
            (BackgroundFit::Native, BackgroundRepeat::Both, 0.7, 0.4),
        ] {
            let mut image = BackgroundImage::new(
                2,
                2,
                vec![
                    240, 30, 10, 255, 10, 30, 240, 128, 20, 220, 60, 64, 250, 0, 250, 0,
                ],
            )?;
            image.fit = fit;
            image.repeat = repeat;
            image.position = [0.0, 1.0];
            image.opacity = opacity;
            let mut options = RenderOptions {
                cell_width: 4,
                cell_height: 4,
                baseline: 3.0,
                padding: 1,
                show_cursor: false,
                background_image: Some(image),
                ..Default::default()
            };
            options.appearance.background_opacity = background_opacity;
            options.appearance.background_opacity_cells = true;
            let cpu = crate::headless::Renderer::new(options.clone())?;
            let mut gpu = resources.renderer(options.clone())?;
            let mut session = crate::Session::replay(crate::SessionOptions {
                columns: 4,
                rows: 3,
                cell_width: 4,
                cell_height: 4,
                ..Default::default()
            })?;
            session.feed(b"\x1b[?25l")?;
            for transition in 0..4 {
                match transition {
                    1 => {
                        session.feed(b"\x1b[1;2H\x1b[48;2;20;180;40m  \x1b[0m")?;
                        for (id, z, color) in [
                            (1, -1073741825i32, [240, 20, 40, 128]),
                            (2, -1, [20, 220, 70, 96]),
                            (3, 1, [20, 40, 240, 160]),
                        ] {
                            session.feed(format!(
                                "\x1b[H\x1b_Ga=T,f=32,i={id},s=1,v=1,c=3,r=2,z={z},q=2;{}\x1b\\",
                                STANDARD.encode(color)
                            ).as_bytes())?;
                        }
                        pollster::block_on(gpu.set_postprocess_shaders(&[
                            PostprocessShader::new(
                                "fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> { return color; }",
                            ),
                        ]))?;
                    }
                    2 => session.resize(5, 4, 4, 4)?,
                    3 => {
                        let uploaded = gpu.effects.background.as_ref().unwrap().clone();
                        pollster::block_on(gpu.set_postprocess_shaders(&[]))?;
                        assert_eq!(gpu.effects.background.as_ref(), Some(&uploaded));
                        session.feed(b"\x1b_Ga=d,d=A,q=2\x1b\\\x1b[2J")?;
                    }
                    _ => {}
                }
                gpu.render(&mut session)?;
                let output = gpu.native_texture();
                let mut readback = Readback::new(&device, output.width(), output.height())?;
                let actual = readback.read(&device, &queue, output)?;
                let reference = cpu.render_session(&mut session)?;
                for (index, (gpu, cpu)) in actual
                    .chunks_exact(4)
                    .zip(reference.rgba().chunks_exact(4))
                    .enumerate()
                {
                    for channel in 0..3 {
                        let expected =
                            ((u32::from(cpu[channel]) * u32::from(cpu[3]) + 127) / 255) as u8;
                        assert!(
                            gpu[channel].abs_diff(expected) <= 3,
                            "{fit:?}/{repeat:?} transition={transition} pixel={index}: GPU={gpu:?} CPU={cpu:?}"
                        );
                        assert!(gpu[channel] <= gpu[3], "premultiplied target contract");
                    }
                    assert!(gpu[3].abs_diff(cpu[3]) <= 1, "alpha at pixel {index}");
                }
                gpu.render(&mut session)?;
                assert_eq!(
                    readback.read(&device, &queue, gpu.native_texture())?,
                    actual
                );
                gpu.trim_caches()?;
                gpu.render(&mut session)?;
                assert_eq!(
                    readback.read(&device, &queue, gpu.native_texture())?,
                    actual
                );
            }
        }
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
