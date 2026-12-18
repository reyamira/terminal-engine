//! Bounded, GPU-complete comparison: 64 processing sessions, 64 versus 1 visible.
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use terminal_engine::{
    Session, SessionOptions,
    dmabuf::vulkan,
    wgpu_renderer::{
        GpuRenderer, GpuResources, ManagedRenderer, Readback, RenderOptions, Source,
        ViewVisibility, wgpu,
    },
};

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const VIEWS: usize = 64;

struct Args {
    frames: usize,
    budget: Option<u64>,
    node: PathBuf,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut args = Self {
            frames: 3,
            budget: None,
            node: std::env::var_os("GIZMO_DRM_RENDER_NODE")
                .map(PathBuf::from)
                .unwrap_or_else(|| "/dev/dri/renderD128".into()),
        };
        let mut input = std::env::args().skip(1);
        while let Some(flag) = input.next() {
            if flag == "--help" {
                println!(
                    "gpu_managed [--frames 3] [--budget-bytes N] [--drm-node PATH]\nCompares 64 active views with 1 active view while all 64 sessions process output.\nTimes GPU completion without readback. Verifies catch-up, eviction, and restoration outside timing.\nDefault inactive budget: shared resources plus one visible renderer."
                );
                std::process::exit(0);
            }
            let value = input
                .next()
                .ok_or_else(|| format!("missing value for {flag}"))?;
            match flag.as_str() {
                "--frames" => args.frames = value.parse()?,
                "--budget-bytes" => args.budget = Some(value.parse()?),
                "--drm-node" => args.node = value.into(),
                _ => return Err(format!("unknown argument {flag}").into()),
            }
        }
        if !(1..=120).contains(&args.frames) {
            return Err("--frames must be between 1 and 120".into());
        }
        Ok(args)
    }
}

fn pixels(renderer: &GpuRenderer) -> Result<Vec<u8>> {
    let target = renderer.native_texture();
    Ok(
        Readback::new(renderer.device(), target.width(), target.height())?.read(
            renderer.device(),
            renderer.queue(),
            target,
        )?,
    )
}

fn wait(device: &wgpu::Device, submission: wgpu::SubmissionIndex) -> Result<()> {
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(2)),
    })?;
    Ok(())
}

fn run(args: &Args, device: &wgpu::Device, queue: &wgpu::Queue, active: usize) -> Result<()> {
    let resources = GpuResources::new(device, queue);
    let options = {
        let mut options: RenderOptions = Default::default();
        options.cell_width = 9;
        options.cell_height = 18;
        options.font_size = 14.0;
        options.padding = 0;
        options.show_cursor = false;
        options
    };
    let mut managed = ManagedRenderer::new(&resources, u64::MAX);
    let mut sessions = (0..VIEWS)
        .map(|_| {
            Session::replay({
                let mut configured: SessionOptions = Default::default();
                configured.columns = 40;
                configured.rows = 10;
                configured.cell_width = options.cell_width;
                configured.cell_height = options.cell_height;
                configured.shell_integration = false;
                configured
            })
        })
        .collect::<terminal_engine::Result<Vec<_>>>()?;
    let ids: Vec<_> = (0..VIEWS)
        .map(|index| {
            managed.insert(
                options.clone(),
                if index == 0 {
                    ViewVisibility::VisibleFocused
                } else {
                    ViewVisibility::VisibleUnfocused
                },
            )
        })
        .collect();
    for session in &mut sessions {
        session.feed(b"\x1b[?25l\x1b[44m\x1b[2J\x1b[Hinitial")?;
    }
    // Warm every renderer so the 1-active case exercises retained-resource eviction.
    let warm = managed.render(
        ids.iter()
            .copied()
            .zip(sessions.iter_mut().map(Source::from)),
    )?;
    wait(device, warm.submission.ok_or("warmup did not submit")?)?;
    let initial = managed.pressure();
    let budget = if active == 1 {
        args.budget.unwrap_or(
            initial.shared_bytes
                + managed
                    .renderer(ids[0])
                    .unwrap()
                    .memory_usage()
                    .total_bytes(),
        )
    } else {
        u64::MAX
    };
    for id in &ids[active..] {
        managed.set_visibility(*id, ViewVisibility::Hidden)?;
    }
    managed.set_budget(budget)?;
    let mut processing = Duration::ZERO;
    let mut rendering = Duration::ZERO;
    for frame in 0..args.frames {
        let start = Instant::now();
        for (index, session) in sessions.iter_mut().enumerate() {
            // Every hidden session receives every output update, not just active ones.
            let output = format!(
                "\x1b[48;2;{};{};{}m\x1b[2J\x1b[Hview {index:02} frame {frame:03}\r\nlatest output: λ 中",
                frame % 255,
                index * 3,
                (frame + index) % 255
            );
            session.feed(output.as_bytes())?;
        }
        processing += start.elapsed();
        let start = Instant::now();
        let update = managed.render(
            ids.iter()
                .copied()
                .zip(sessions.iter_mut().map(Source::from)),
        )?;
        if update.rendered_views != active {
            return Err("wrong active view count".into());
        }
        wait(
            device,
            update.submission.ok_or("visible frame did not submit")?,
        )?;
        rendering += start.elapsed();
    }
    let pressure = managed.pressure();
    println!(
        "sessions=64 active={active} frames={} session_processing_ms={:.3} gpu_complete_ms={:.3} retained_views={} retained_bytes={} shared_bytes={} budget_bytes={} pressure_bytes={} evictions={}",
        args.frames,
        processing.as_secs_f64() * 1000.0 / args.frames as f64,
        rendering.as_secs_f64() * 1000.0 / args.frames as f64,
        pressure.retained_views,
        pressure.retained_bytes,
        pressure.shared_bytes,
        pressure.budget_bytes,
        pressure.over_budget_bytes,
        pressure.evictions
    );

    if active == 1 {
        // Compare the resumed hidden output against a fresh authoritative render.
        let last = VIEWS - 1;
        managed.set_visibility(ids[last], ViewVisibility::VisibleUnfocused)?;
        let resumed = managed.render([(ids[last], Source::from(&mut sessions[last]))])?;
        wait(device, resumed.submission.ok_or("resume did not submit")?)?;
        let mut reference = resources.renderer(options.clone())?;
        reference.render(&mut sessions[last])?;
        if pixels(managed.renderer(ids[last]).unwrap())? != pixels(&reference)? {
            return Err("hidden output did not catch up".into());
        }
        drop(reference);
        // A zero budget must release every inactive renderer, including textures.
        for id in &ids {
            managed.set_visibility(*id, ViewVisibility::Suspended)?;
        }
        let empty = managed.set_budget(0)?;
        if empty.retained_views != 0 || empty.retained_bytes != 0 {
            return Err("inactive renderer eviction did not release owned allocations".into());
        }
        sessions[last].feed(b"\x1b[42m\x1b[2J\x1b[Hafter eviction")?;
        let skipped = managed.render(
            ids.iter()
                .copied()
                .zip(sessions.iter_mut().map(Source::from)),
        )?;
        if skipped.submission.is_some() || skipped.rendered_views != 0 {
            return Err("suspended views submitted GPU work".into());
        }
        managed.set_budget(budget)?;
        managed.set_visibility(ids[last], ViewVisibility::VisibleFocused)?;
        let restored = managed.render([(ids[last], Source::from(&mut sessions[last]))])?;
        if restored.restored_views != 1 {
            return Err("evicted view did not restore".into());
        }
        wait(device, restored.submission.ok_or("restore did not submit")?)?;
        let mut reference = resources.renderer(options)?;
        reference.render(&mut sessions[last])?;
        if pixels(managed.renderer(ids[last]).unwrap())? != pixels(&reference)? {
            return Err("restored output is stale".into());
        }
        println!(
            "verified hidden_catch_up=true suspended_submissions=0 inactive_budget_eviction=true restored_pixels=true"
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse()?;
    let (device, queue) = pollster::block_on(async {
        let adapter = vulkan::adapter(&args.node).await?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            return Err("a hardware Vulkan adapter is required".into());
        }
        println!(
            "adapter={} backend={:?} driver={} {}",
            info.name, info.backend, info.driver, info.driver_info
        );
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
            adapter
                .request_device(&GpuResources::recommended_device_descriptor())
                .await?,
        )
    })?;
    run(&args, &device, &queue, 64)?;
    run(&args, &device, &queue, 1)
}
