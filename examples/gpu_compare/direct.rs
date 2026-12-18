//! GPU-complete presentation batches, with one real observer/target per view.
use super::egl_present::Presenter;
use super::{Args, CASES, COLUMNS, ROWS, Result, Run, report, save, session, workload};
use std::time::Instant;
use terminal_engine::{
    EglDevice, NativeGpuRenderer as EglRenderer, Session, View,
    dmabuf::vulkan,
    wgpu_renderer::{
        GpuBatch, GpuRenderer, GpuResources, PresentationTarget, Readback, RenderOptions, wgpu,
    },
};

struct EglView {
    renderer: EglRenderer,
    generation: u64,
}
struct WgpuView {
    renderer: GpuRenderer,
    target: PresentationTarget,
}

enum Backend {
    Egl {
        views: Vec<EglView>,
        // Drop the borrowed consumer before the device, including on errors.
        presenter: Presenter,
        _device: EglDevice,
        identity: String,
        cell: (u32, u32),
        baseline: f32,
    },
    Wgpu {
        views: Vec<WgpuView>,
        device: wgpu::Device,
        queue: wgpu::Queue,
        resources: GpuResources,
        identity: String,
        cell: (u32, u32),
    },
}

impl Backend {
    fn new(args: &Args, name: &str) -> Result<Self> {
        match name {
            "egl" => {
                let device = EglDevice::new(args.node.to_str().ok_or("DRM path is not UTF-8")?)?;
                let mut presenter = Presenter::new(device.handles())?;
                let mut views = Vec::with_capacity(args.views);
                for _ in 0..args.views {
                    // SAFETY: One owner thread; the shared device outlives all renderers.
                    let renderer = unsafe {
                        EglRenderer::from_egl(&args.family, args.points, presenter.handles())?
                    };
                    views.push(EglView {
                        renderer,
                        generation: 0,
                    });
                }
                let renderer = &views[0].renderer;
                let metrics = renderer.metrics();
                let cell = (metrics.width, metrics.height);
                let baseline = renderer.baseline()? as f32;
                let identity = renderer.graphics_info()?.to_string();
                if identity.to_ascii_lowercase().contains("llvmpipe")
                    || identity.to_ascii_lowercase().contains("softpipe")
                {
                    return Err("EGL software renderer is not a hardware comparison".into());
                }
                presenter.create_targets((COLUMNS * cell.0, ROWS * cell.1), args.views)?;
                Ok(Self::Egl {
                    views,
                    presenter,
                    _device: device,
                    identity,
                    cell,
                    baseline,
                })
            }
            "wgpu" => pollster::block_on(async {
                let cell = args.cell.ok_or("WGPU child requires EGL --cell")?;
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
                let (device, queue) = adapter
                    .request_device(&GpuResources::recommended_device_descriptor())
                    .await?;
                let resources = GpuResources::new(&device, &queue);
                let mut views = Vec::with_capacity(args.views);
                for _ in 0..args.views {
                    let renderer = resources.renderer({
                        let mut options: RenderOptions = Default::default();
                        options.font_family = args.family.clone();
                        options.font_size = args.points * 96.0 / 72.0;
                        options.cell_width = cell.0;
                        options.cell_height = cell.1;
                        options.baseline = args.baseline;
                        options.padding = 0;
                        options.show_cursor = false;
                        options
                    })?;
                    let target = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("direct offscreen presentation target"),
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
                    views.push(WgpuView {
                        renderer,
                        target: PresentationTarget::new(target),
                    });
                }
                Ok(Self::Wgpu {
                    views,
                    device,
                    queue,
                    resources,
                    identity,
                    cell,
                })
            }),
            _ => Err("unknown backend".into()),
        }
    }

    fn cell(&self) -> (u32, u32) {
        match self {
            Self::Egl { cell, .. } | Self::Wgpu { cell, .. } => *cell,
        }
    }
    fn identity(&self) -> &str {
        match self {
            Self::Egl { identity, .. } | Self::Wgpu { identity, .. } => identity,
        }
    }
    fn baseline(&self) -> Option<f32> {
        match self {
            Self::Egl { baseline, .. } => Some(*baseline),
            Self::Wgpu { .. } => None,
        }
    }

    fn frame(&mut self, observers: &mut [View], batch_size: usize) -> Result<()> {
        match self {
            Self::Egl {
                views, presenter, ..
            } => {
                for (index, (view, observer)) in views.iter_mut().zip(observers).enumerate() {
                    let mut frame = observer
                        .render_gpu(&mut view.renderer)?
                        .ok_or("EGL dropped an expected changed view frame")?;
                    if frame.info().generation <= view.generation {
                        return Err("EGL view generation did not advance".into());
                    }
                    view.generation = frame.info().generation;
                    // SAFETY: This live pbuffer uses the renderer's exact external
                    // context/share group; only this loop writes its framebuffer.
                    unsafe {
                        frame.present_egl(
                            presenter.target(index),
                            frame.info().width,
                            frame.info().height,
                        )?;
                    }
                    frame.release()?;
                }
                presenter.wait()?;
            }
            Self::Wgpu {
                views,
                device,
                resources,
                ..
            } => {
                let mut last = None;
                for (chunk, sources) in views
                    .chunks_mut(batch_size)
                    .zip(observers.chunks_mut(batch_size))
                {
                    let mut batch = GpuBatch::new(resources)?;
                    for (view, observer) in chunk.iter_mut().zip(sources) {
                        batch.render_damage(&mut view.renderer, observer, &view.target)?;
                    }
                    last = batch.submit()?;
                }
                device.poll(wgpu::PollType::Wait {
                    submission_index: last,
                    timeout: Some(std::time::Duration::from_secs(2)),
                })?;
            }
        }
        Ok(())
    }

    fn verify(&mut self, args: &Args, marker: [u8; 3]) -> Result<()> {
        let cell = self.cell();
        let dimensions = (COLUMNS * cell.0, ROWS * cell.1);
        let mut rgba = Vec::new();
        match self {
            Self::Egl {
                views, presenter, ..
            } => {
                for (index, view) in views.iter().enumerate() {
                    presenter.readback(index, &mut rgba)?;
                    workload::check_marker(&rgba, dimensions.0, cell, marker)?;
                    if view.renderer.stats()?.readbacks != 0 {
                        return Err("direct mode performed producer readback".into());
                    }
                    save_view(args, "egl", index, &rgba, dimensions)?;
                }
            }
            Self::Wgpu {
                views,
                device,
                queue,
                ..
            } => {
                // Allocate diagnostic staging only after every measured workload.
                let mut readback = Readback::new(device, dimensions.0, dimensions.1)?;
                for (index, view) in views.iter().enumerate() {
                    readback.read_into(device, queue, view.target.texture(), &mut rgba)?;
                    workload::check_marker(&rgba, dimensions.0, cell, marker)?;
                    save_view(args, "wgpu", index, &rgba, dimensions)?;
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        if let Self::Egl { views, .. } = self {
            for view in views {
                let stats = view.renderer.stats()?;
                if stats.failures != 0
                    || stats.leases != stats.releases
                    || stats.skipped != 0
                    || stats.readbacks != 0
                {
                    return Err(format!("unexpected direct EGL counters: {stats:?}").into());
                }
                view.renderer.close()?;
            }
        }
        // The fields release renderers, then pbuffers, then the shared device.
        Ok(())
    }
}

fn save_view(
    args: &Args,
    name: &str,
    index: usize,
    rgba: &[u8],
    dimensions: (u32, u32),
) -> Result<()> {
    let suffix = if index == 0 {
        String::new()
    } else {
        format!("-view-{index}")
    };
    save(
        &args.output.join(format!("{name}-unicode_graphics{suffix}")),
        rgba,
        dimensions,
    )
}

pub(super) fn child(args: &Args, name: &str) -> Result<()> {
    let cpu_start = report::cpu_seconds()?;
    let init = Instant::now();
    let mut backend = Backend::new(args, name)?;
    let cell = backend.cell();
    let mut sources = (0..args.views)
        .map(|_| session(cell))
        .collect::<Result<Vec<Session>>>()?;
    feed_all(&mut sources, workload::fixture().as_bytes())?;
    let mut observers = sources
        .iter()
        .map(Session::view)
        .collect::<terminal_engine::Result<Vec<_>>>()?;
    backend.frame(&mut observers, args.batch_size.get())?;
    let mut run = Run {
        backend: name.into(), mode: "direct".into(), views: args.views,
        wgpu_views_per_submission: (name == "wgpu").then_some(args.batch_size.get().min(args.views)),
        adapter: backend.identity().into(), pci_device: report::pci_device(&args.node)?,
        font_family: args.family.clone(), fontconfig_match: report::font_match(&args.family)?,
        font_points: args.points, font_pixels: args.points * 96.0 / 72.0,
        configured_wgpu_baseline: if args.baseline_override { args.baseline } else { backend.baseline().unwrap_or(args.baseline) },
        native_baseline: backend.baseline(),
        cell, dimensions: (COLUMNS * cell.0, ROWS * cell.1), warmup_frames_per_workload: args.warmup,
        requested_vulkan_layers: std::env::var("VK_INSTANCE_LAYERS").unwrap_or_default(),
        wgpu_validation: std::env::var("WGPU_VALIDATION").ok(),
        completion_boundary: "VT feed to every independent Session -> one real View render per Session -> GPU presentation to distinct offscreen targets -> synchronized GPU completion (two-second wait deadline); no timed pixel readback".into(),
        init_wall_ms: init.elapsed().as_secs_f64() * 1000.0,
        init_cpu_ms: (report::cpu_seconds()? - cpu_start) * 1000.0,
        memory_after_init: report::memory()?, workloads: Vec::new(),
    };
    run.memory_after_init.require_device(&run.pci_device)?;
    let mut final_marker = [0; 3];
    for case in CASES {
        feed_all(&mut sources, workload::fixture().as_bytes())?;
        backend.frame(&mut observers, args.batch_size.get())?;
        let mut samples = report::FrameSamples::new(args.frames);
        for index in 0..args.warmup + args.frames {
            let (input, marker) = workload::update(case, index)?;
            samples.measure(index >= args.warmup, input.len() * args.views, || {
                feed_all(&mut sources, input.as_bytes())?;
                backend.frame(&mut observers, args.batch_size.get())
            })?;
            final_marker = marker;
        }
        let memory = report::memory()?;
        memory.require_device(&run.pci_device)?;
        let mut measurement = samples.finish(case, memory);
        measurement.set_direct(args.views);
        println!(
            "{name} {case} views={}: batch median={:.3}ms p95={:.3}ms GPU-complete views/s={:.1} cpu={:.3}ms/batch",
            args.views,
            measurement.median_ms,
            measurement.p95_ms,
            measurement.completed_views_per_second.unwrap(),
            measurement.cpu_ms_per_frame
        );
        run.workloads.push(measurement);
    }
    backend.verify(args, final_marker)?;
    backend.finish()?;
    std::fs::write(
        args.output.join(format!("{name}.json")),
        serde_json::to_vec_pretty(&run)?,
    )?;
    Ok(())
}

fn feed_all(sources: &mut [Session], input: &[u8]) -> Result<()> {
    for source in sources {
        source.feed(input)?;
    }
    Ok(())
}
