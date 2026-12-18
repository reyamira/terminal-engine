use super::{Args, COLUMNS, ROWS, Result, egl_present::Presenter};
use terminal_engine::{
    EglDevice, NativeGpuRenderer as EglRenderer, View,
    dmabuf::vulkan,
    wgpu_renderer::{GpuRenderer, GpuResources, PresentationTarget, Readback, RenderOptions, wgpu},
};

pub(super) enum Backend {
    Egl {
        renderer: EglRenderer,
        presenter: Presenter,
        _device: EglDevice,
        generation: u64,
        cell: (u32, u32),
        baseline: f32,
        identity: String,
    },
    Wgpu {
        renderer: GpuRenderer,
        target: PresentationTarget,
        timestamps: Vec<wgpu::QuerySet>,
        device: wgpu::Device,
        queue: wgpu::Queue,
        cell: (u32, u32),
        identity: String,
    },
}
impl Backend {
    pub fn new(args: &Args, name: &str) -> Result<Self> {
        match name {
            "egl" => {
                let device = EglDevice::new(args.node.to_str().ok_or("DRM path is not UTF-8")?)?;
                let mut presenter = Presenter::new(device.handles())?;
                // SAFETY: The external context and device outlive this owner-thread renderer.
                let renderer =
                    unsafe { EglRenderer::from_egl(&args.font, args.points, presenter.handles())? };
                let metrics = renderer.metrics();
                let cell = (metrics.width, metrics.height);
                let baseline = renderer.baseline()? as f32;
                let identity = renderer.graphics_info()?.to_string();
                if identity.to_ascii_lowercase().contains("llvmpipe")
                    || identity.to_ascii_lowercase().contains("softpipe")
                {
                    return Err("software EGL is not a hardware comparison".into());
                }
                presenter.create_targets((COLUMNS * cell.0, ROWS * cell.1), 1)?;
                Ok(Self::Egl {
                    renderer,
                    presenter,
                    _device: device,
                    generation: 0,
                    cell,
                    baseline,
                    identity,
                })
            }
            "wgpu" => pollster::block_on(async {
                let cell = args.cell.ok_or("WGPU requires matched --cell")?;
                let adapter = vulkan::adapter(&args.node).await?;
                let info = adapter.get_info();
                let identity = format!(
                    "{} {:?} vendor={:#x} device={:#x} driver={} {}",
                    info.name,
                    info.backend,
                    info.vendor,
                    info.device,
                    info.driver,
                    info.driver_info
                );
                let mut descriptor = GpuResources::recommended_device_descriptor();
                let timing = wgpu::Features::TIMESTAMP_QUERY
                    | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
                let supported = adapter.features().contains(timing);
                if supported {
                    descriptor.required_features |= timing;
                }
                let (device, queue) = adapter.request_device(&descriptor).await?;
                let mut timestamps = Vec::new();
                if supported {
                    for start in
                        (0..args.frames as u32 * 2).step_by(wgpu::QUERY_SET_MAX_QUERIES as usize)
                    {
                        timestamps.push(device.create_query_set(&wgpu::QuerySetDescriptor {
                            label: Some("Kitty render and presentation timestamps"),
                            ty: wgpu::QueryType::Timestamp,
                            count:
                                (args.frames as u32 * 2 - start).min(wgpu::QUERY_SET_MAX_QUERIES),
                        }));
                    }
                }
                let resources = GpuResources::new(&device, &queue);
                let renderer = resources.renderer({
                    let mut options: RenderOptions = Default::default();
                    options.font_family = args.font.clone();
                    options.font_size = args.points * 96.0 / 72.0;
                    options.cell_width = cell.0;
                    options.cell_height = cell.1;
                    options.baseline = args.baseline;
                    options.padding = 0;
                    options.show_cursor = false;
                    options
                })?;
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("Kitty benchmark presentation target"),
                    size: wgpu::Extent3d {
                        width: COLUMNS * cell.0,
                        height: ROWS * cell.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    texture_binding_view_dimension: None,
                    format: renderer.texture_format(),
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                Ok(Self::Wgpu {
                    renderer,
                    target: PresentationTarget::new(texture),
                    timestamps,
                    device,
                    queue,
                    cell,
                    identity,
                })
            }),
            _ => Err("unknown backend".into()),
        }
    }
    pub fn cell(&self) -> (u32, u32) {
        match self {
            Self::Egl { cell, .. } | Self::Wgpu { cell, .. } => *cell,
        }
    }
    pub fn identity(&self) -> &str {
        match self {
            Self::Egl { identity, .. } | Self::Wgpu { identity, .. } => identity,
        }
    }
    pub fn baseline(&self) -> Option<f32> {
        match self {
            Self::Egl { baseline, .. } => Some(*baseline),
            Self::Wgpu { .. } => None,
        }
    }
    pub fn frame(&mut self, view: &mut View, sample: Option<usize>) -> Result<f64> {
        let start = std::time::Instant::now();
        let submitted;
        match self {
            Self::Egl {
                renderer,
                presenter,
                generation,
                ..
            } => {
                let mut frame = view
                    .render_gpu(renderer)?
                    .ok_or("EGL skipped a changed image frame")?;
                if frame.info().generation <= *generation {
                    return Err("EGL frame generation did not advance".into());
                }
                *generation = frame.info().generation;
                // SAFETY: The pbuffer belongs to this renderer's external share group.
                unsafe {
                    frame.present_egl(
                        presenter.target(0),
                        frame.info().width,
                        frame.info().height,
                    )?;
                }
                frame.release()?;
                submitted = start.elapsed();
                presenter.wait()?;
            }
            Self::Wgpu {
                renderer,
                target,
                timestamps,
                queue,
                device,
                ..
            } => {
                let query = sample.and_then(|i| {
                    let index = i as u32 * 2;
                    timestamps
                        .get((index / wgpu::QUERY_SET_MAX_QUERIES) as usize)
                        .map(|set| (set, index % wgpu::QUERY_SET_MAX_QUERIES))
                });
                let mut encoder = device.create_command_encoder(&Default::default());
                if let Some((set, i)) = query {
                    encoder.write_timestamp(set, i);
                }
                renderer.encode(view, &mut encoder)?;
                let receipt = renderer.encode_present_damage(&mut encoder, target)?;
                if let Some((set, i)) = query {
                    encoder.write_timestamp(set, i + 1);
                }
                let submission = queue.submit([encoder.finish()]);
                submitted = start.elapsed();
                receipt.commit();
                device.poll(wgpu::PollType::Wait {
                    submission_index: submission,
                    timeout: Some(std::time::Duration::from_secs(2)),
                })?;
            }
        }
        Ok(submitted.as_secs_f64() * 1000.0)
    }

    // Resolve only after all measured frames. Queue writes precede the first
    // timestamp; this interval covers encoded commands, not upload staging.
    pub fn gpu_ms(&self) -> Result<Option<super::Summary>> {
        let Self::Wgpu {
            device,
            queue,
            timestamps,
            ..
        } = self
        else {
            return Ok(None);
        };
        if timestamps.is_empty() {
            return Ok(None);
        }
        let mut samples = Vec::new();
        for set in timestamps {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Kitty timestamp results"),
                size: u64::from(set.count()) * 8,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.resolve_query_set(set, 0..set.count(), &buffer, 0);
            queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            wgpu::util::DownloadBuffer::read_buffer(
                device,
                queue,
                &buffer.slice(..),
                move |data| {
                    let _ = tx.send(data);
                },
            );
            device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(2)),
            })?;
            let bytes = rx.try_recv()??;
            for pair in bytes.chunks_exact(16) {
                let begin = u64::from_ne_bytes(pair[..8].try_into()?);
                let end = u64::from_ne_bytes(pair[8..].try_into()?);
                let ticks = end
                    .checked_sub(begin)
                    .ok_or("non-monotonic GPU timestamps")?;
                samples.push(ticks as f64 * f64::from(queue.get_timestamp_period()) / 1e6);
            }
        }
        Ok(Some(super::summary(samples)))
    }
    // Called only outside timing. Diagnostic staging is not part of retained memory.
    pub fn read(&mut self) -> Result<Vec<u8>> {
        let cell = self.cell();
        let mut rgba = Vec::new();
        match self {
            Self::Egl { presenter, .. } => presenter.readback(0, &mut rgba)?,
            Self::Wgpu {
                device,
                queue,
                target,
                ..
            } => {
                Readback::new(device, COLUMNS * cell.0, ROWS * cell.1)?.read_into(
                    device,
                    queue,
                    target.texture(),
                    &mut rgba,
                )?;
            }
        }
        Ok(rgba)
    }
    pub fn finish(&mut self) -> Result<()> {
        if let Self::Egl { renderer, .. } = self {
            let stats = renderer.stats()?;
            if stats.failures != 0
                || stats.leases != stats.releases
                || stats.skipped != 0
                || stats.readbacks != 0
            {
                return Err(format!("unexpected native GPU counters: {stats:?}").into());
            }
            renderer.close()?;
        }
        Ok(())
    }
}
