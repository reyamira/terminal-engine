//! Isolated EGL versus Vulkan/WGPU readback or GPU-only presentation comparison.
//! cargo run --release --features render-cpu,render-gpu,native-offscreen,vulkan-interop --example gpu_compare -- --frames 21 --output target/gpu-compare
mod backend;
mod direct;
mod egl_present;
mod report;
mod workload;

use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};
use terminal_engine::{Session, SessionOptions, Theme};

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const COLUMNS: u32 = 80;
const ROWS: u32 = 24;
const CASES: [&str; 4] = ["sparse", "scroll", "full_repaint", "unicode_graphics"];

#[derive(Clone, Debug)]
struct Args {
    output: PathBuf,
    frames: usize,
    warmup: usize,
    family: String,
    points: f32,
    baseline: f32,
    baseline_override: bool,
    direct: bool,
    views: usize,
    batch_size: std::num::NonZeroUsize,
    view_matrix: Vec<usize>,
    node: PathBuf,
    child: Option<String>,
    cell: Option<(u32, u32)>,
}
impl Args {
    fn parse() -> Result<Self> {
        let mut args = Self {
            output: "target/gpu-compare".into(),
            frames: 21,
            warmup: 3,
            family: "DejaVu Sans Mono".into(),
            points: 12.0,
            baseline: 16.0,
            baseline_override: false,
            direct: false,
            views: 1,
            batch_size: terminal_engine::wgpu_renderer::ManagedRenderer::DEFAULT_BATCH_SIZE,
            view_matrix: vec![1, 4, 16, 32, 64],
            node: "/dev/dri/renderD128".into(),
            child: None,
            cell: None,
        };
        let mut input = std::env::args().skip(1);
        while let Some(flag) = input.next() {
            if flag == "--help" {
                println!(
                    "Use --batch-size N to limit WGPU views per direct submission (default {}).",
                    args.batch_size
                );
                println!(
                    "gpu_compare [--direct] [--views 1,4,16,32,64] [--frames 21] [--warmup 3] [--output DIR] [--font FAMILY] [--points 12] [--baseline PX] [--drm-node /dev/dri/renderD128]\nDefault: serial feed -> render -> blocking RGBA readback.\n--direct: serial GPU-complete batches of real Views, GPU presentation to independent offscreen targets, no timed readback. Each backend/view count runs in an isolated process.\nBaseline defaults to EGL's measured physical-pixel baseline. Font pixels = points * 96 / 72."
                );
                std::process::exit(0);
            }
            if flag == "--direct" {
                args.direct = true;
                continue;
            }
            let value = input
                .next()
                .ok_or_else(|| format!("missing value for {flag}"))?;
            match flag.as_str() {
                "--output" => args.output = value.into(),
                "--frames" => args.frames = value.parse()?,
                "--warmup" => args.warmup = value.parse()?,
                "--font" => args.family = value,
                "--points" => args.points = value.parse()?,
                "--baseline" => {
                    args.baseline = value.parse()?;
                    args.baseline_override = true;
                }
                "--batch-size" => args.batch_size = value.parse()?,
                "--views" => {
                    args.view_matrix = value
                        .split(',')
                        .map(str::parse)
                        .collect::<std::result::Result<_, _>>()?;
                    args.views = *args.view_matrix.first().ok_or("empty view counts")?;
                }
                "--drm-node" => args.node = value.into(),
                "--child" => args.child = Some(value),
                "--cell" => {
                    let (w, h) = value.split_once('x').ok_or("invalid --cell")?;
                    args.cell = Some((w.parse()?, h.parse()?));
                }
                _ => return Err(format!("unknown argument {flag}").into()),
            }
        }
        if args.frames < 2
            || args.frames > 10000
            || args.warmup > 1000
            || !args.points.is_finite()
            || args.points <= 0.0
            || !args.baseline.is_finite()
            || args.baseline <= 0.0
            || args
                .view_matrix
                .iter()
                .any(|count| ![1, 4, 16, 32, 64].contains(count))
        {
            return Err("invalid frame count or font metrics".into());
        }
        Ok(args)
    }
}

#[derive(Serialize, Deserialize)]
struct Run {
    backend: String,
    mode: String,
    views: usize,
    wgpu_views_per_submission: Option<usize>,
    adapter: String,
    pci_device: String,
    font_family: String,
    fontconfig_match: String,
    font_points: f32,
    font_pixels: f32,
    configured_wgpu_baseline: f32,
    native_baseline: Option<f32>,
    cell: (u32, u32),
    dimensions: (u32, u32),
    warmup_frames_per_workload: usize,
    requested_vulkan_layers: String,
    wgpu_validation: Option<String>,
    completion_boundary: String,
    init_wall_ms: f64,
    init_cpu_ms: f64,
    memory_after_init: report::Memory,
    workloads: Vec<report::Measurement>,
}

fn session(cell: (u32, u32)) -> Result<Session> {
    let mut session = Session::replay({
        let mut options: SessionOptions = Default::default();
        options.columns = COLUMNS;
        options.rows = ROWS;
        options.cell_width = cell.0;
        options.cell_height = cell.1;
        options.shell_integration = false;
        options
    })?;
    session.set_theme(&Theme {
        foreground: Some(0xd5deef),
        background: Some(0x101827),
        ..Default::default()
    })?;
    session.feed(b"\x1b[?25l")?;
    Ok(session)
}

fn save(path: &Path, rgba: &[u8], dimensions: (u32, u32)) -> Result<()> {
    let pixmap = tiny_skia::Pixmap::from_vec(
        rgba.to_vec(),
        tiny_skia::IntSize::from_wh(dimensions.0, dimensions.1).ok_or("invalid dimensions")?,
    )
    .ok_or("incorrect RGBA size")?;
    pixmap.save_png(path.with_extension("png"))?;
    std::fs::write(path.with_extension("rgba"), rgba)?;
    Ok(())
}

fn child(args: &Args, name: &str) -> Result<()> {
    let init_cpu = report::cpu_seconds()?;
    let init = Instant::now();
    let mut backend = backend::Backend::new(args, name)?;
    let native_baseline = if name == "egl" {
        Some(backend.baseline()?)
    } else {
        None
    };
    let cell = backend.cell();
    let dimensions = (COLUMNS * cell.0, ROWS * cell.1);
    let init_wall_ms = init.elapsed().as_secs_f64() * 1000.0;
    let init_cpu_ms = (report::cpu_seconds()? - init_cpu) * 1000.0;
    let memory_after_init = report::memory()?;
    let mut run = Run {
        backend: name.into(), mode: "readback".into(), views: 1,
        adapter: backend.identity().into(), pci_device: report::pci_device(&args.node)?,
        font_family: args.family.clone(), fontconfig_match: report::font_match(&args.family)?,
        font_points: args.points, font_pixels: args.points * 96.0 / 72.0,
        configured_wgpu_baseline: if args.baseline_override { args.baseline } else { native_baseline.unwrap_or(args.baseline) },
        native_baseline, cell, dimensions,
        warmup_frames_per_workload: args.warmup,
        requested_vulkan_layers: std::env::var("VK_INSTANCE_LAYERS").unwrap_or_default(),
        wgpu_validation: std::env::var("WGPU_VALIDATION").ok(),
        wgpu_views_per_submission: None,
        completion_boundary: "VT feed -> render -> blocking CPU-owned top-left opaque RGBA8 readback (includes channel/origin normalization); serial, no presentation".into(),
        init_wall_ms, init_cpu_ms, memory_after_init, workloads: Vec::new(),
    };
    let mut rgba = Vec::with_capacity(dimensions.0 as usize * dimensions.1 as usize * 4);
    let mut session = session(cell)?;
    for case in CASES {
        session.feed(workload::fixture().as_bytes())?;
        backend.frame(&mut session, &mut rgba)?;
        let mut samples = report::FrameSamples::new(args.frames);
        for index in 0..args.warmup + args.frames {
            let (input, marker) = workload::update(case, index)?;
            samples.measure(index >= args.warmup, input.len(), || {
                session.feed(input.as_bytes())?;
                backend.frame(&mut session, &mut rgba)
            })?;
            workload::check_marker(&rgba, dimensions.0, cell, marker)?;
        }
        let memory = report::memory()?;
        memory.require_device(&run.pci_device)?;
        save(
            &args.output.join(format!("{name}-{case}")),
            &rgba,
            dimensions,
        )?;
        let mut measurement = samples.finish(case, memory);
        measurement.set_frame_bytes(rgba.len());
        println!(
            "{name} {case}: median={:.3}ms p95={:.3}ms readback_fps={:.1} cpu={:.3}ms/frame",
            measurement.median_ms,
            measurement.p95_ms,
            measurement.readback_frames_per_second.unwrap(),
            measurement.cpu_ms_per_frame
        );
        run.workloads.push(measurement);
    }
    backend.finish()?;
    std::fs::write(
        args.output.join(format!("{name}.json")),
        serde_json::to_vec_pretty(&run)?,
    )?;
    Ok(())
}

fn launch(args: &Args, name: &str, cell: Option<(u32, u32)>) -> Result<Run> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            "--child",
            name,
            "--frames",
            &args.frames.to_string(),
            "--warmup",
            &args.warmup.to_string(),
            "--font",
            &args.family,
            "--points",
            &args.points.to_string(),
            "--output",
        ])
        .arg(&args.output)
        .arg("--drm-node")
        .arg(&args.node)
        .env("EGL_PLATFORM", "surfaceless")
        .env("GIZMO_DRM_RENDER_NODE", &args.node)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY");
    if let Some((w, h)) = cell {
        command.args(["--cell", &format!("{w}x{h}")]);
    }
    if args.baseline_override || name == "wgpu" {
        command.args(["--baseline", &args.baseline.to_string()]);
    }
    if args.direct {
        command.args(["--direct", "--views", &args.views.to_string()]);
        command.args(["--batch-size", &args.batch_size.to_string()]);
    }
    let output = command.output()?;
    std::fs::write(
        args.output.join(format!("{name}.stdout.log")),
        &output.stdout,
    )?;
    std::fs::write(
        args.output.join(format!("{name}.stderr.log")),
        &output.stderr,
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success()
        || [&stdout, &stderr]
            .iter()
            .any(|text| text.contains("VUID-") || text.contains("Validation Error"))
    {
        return Err(format!("{name} failed ({}): {stderr}", output.status).into());
    }
    Ok(serde_json::from_slice(&std::fs::read(
        args.output.join(format!("{name}.json")),
    )?)?)
}

fn main() -> Result<()> {
    let args = Args::parse()?;
    std::fs::create_dir_all(&args.output)?;
    if let Some(name) = &args.child {
        return if args.direct {
            direct::child(&args, name)
        } else {
            child(&args, name)
        };
    }
    if args.direct {
        for count in &args.view_matrix {
            let mut scaled = args.clone();
            scaled.views = *count;
            scaled.output = args.output.join(format!("views-{count}"));
            std::fs::create_dir_all(&scaled.output)?;
            compare_pair(&scaled)?;
        }
    } else {
        compare_pair(&args)?;
    }
    Ok(())
}

fn compare_pair(args: &Args) -> Result<()> {
    let egl = launch(args, "egl", None)?;
    let mut matched = args.clone();
    if !args.baseline_override {
        matched.baseline = egl.native_baseline.ok_or("EGL baseline was not measured")?;
    }
    let wgpu = launch(&matched, "wgpu", Some(egl.cell))?;
    if egl.pci_device != wgpu.pci_device
        || egl.cell != wgpu.cell
        || egl.fontconfig_match != wgpu.fontconfig_match
    {
        return Err("backend GPU/font/geometry mismatch".into());
    }
    report::compare(&args.output, &egl, &wgpu)?;
    println!(
        "GPU={} cell={}x{} baseline={}px mode={} views={}; results: {}",
        egl.pci_device,
        egl.cell.0,
        egl.cell.1,
        matched.baseline,
        egl.mode,
        egl.views,
        args.output.display()
    );
    Ok(())
}
