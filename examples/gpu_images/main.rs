//! Matched, isolated EGL and GPU-native WGPU Kitty composition; no timed readback.
mod backend;
#[path = "../gpu_compare/egl_present.rs"]
mod egl_present;
#[path = "../gpu_support/memory.rs"]
mod memory;
mod workload;

use serde::{Deserialize, Serialize};
use std::{path::PathBuf, process::Command, time::Instant};
use terminal_engine::{Session, SessionOptions, Theme};
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const COLUMNS: u32 = 96;
const ROWS: u32 = 32;

#[derive(Clone)]
struct Args {
    output: PathBuf,
    frames: usize,
    warmup: usize,
    image_size: (u32, u32),
    node: PathBuf,
    font: String,
    points: f32,
    cell: Option<(u32, u32)>,
    baseline: f32,
    child: Option<String>,
}
impl Args {
    fn parse() -> Result<Self> {
        let mut args = Self {
            output: "target/gpu-images".into(),
            frames: 21,
            warmup: 3,
            image_size: (2048, 1024),
            node: "/dev/dri/renderD128".into(),
            font: "DejaVu Sans Mono".into(),
            points: 12.0,
            cell: None,
            baseline: 16.0,
            child: None,
        };
        let mut input = std::env::args().skip(1);
        while let Some(flag) = input.next() {
            if flag == "--help" {
                println!(
                    "gpu_images [--frames 21] [--warmup 3] [--image-size 2048x1024] [--output DIR] [--drm-node /dev/dri/renderD128] [--font FAMILY] [--points 12]\nTwo deterministic RGBA rasters, including partial alpha. Four workloads: repeated overlap, sparse reuse, movement, full replacement/upload. Separate processes use one DRM GPU and EGL-matched cell metrics. JSON reports process CPU and GPU-complete wall medians/p95. Input generation, base64 encoding, source checks, and readback are outside timing. Parsing is measured separately from render/present/wait; total includes both. Short runs have low statistical power."
                );
                std::process::exit(0);
            }
            let value = input
                .next()
                .ok_or_else(|| format!("missing value for {flag}"))?;
            match flag.as_str() {
                "--output" => args.output = value.into(),
                "--frames" => args.frames = value.parse()?,
                "--warmup" => args.warmup = value.parse()?,
                "--image-size" => args.image_size = dimensions(&value)?,
                "--drm-node" => args.node = value.into(),
                "--font" => args.font = value,
                "--points" => args.points = value.parse()?,
                "--cell" => args.cell = Some(dimensions(&value)?),
                "--baseline" => args.baseline = value.parse()?,
                "--child" => args.child = Some(value),
                _ => return Err(format!("unknown argument {flag}").into()),
            }
        }
        if !(2..=10000).contains(&args.frames)
            || args.warmup > 1000
            || args.image_size.0 < 512
            || args.image_size.1 < 512
            || u64::from(args.image_size.0) * u64::from(args.image_size.1) > 16_777_216
            || !args.points.is_finite()
            || args.points <= 0.0
            || !args.baseline.is_finite()
            || args.baseline <= 0.0
        {
            return Err("invalid frame count, image size, or font metrics".into());
        }
        Ok(args)
    }
}
fn dimensions(value: &str) -> Result<(u32, u32)> {
    let (w, h) = value.split_once('x').ok_or("expected WIDTHxHEIGHT")?;
    let size = (w.parse()?, h.parse()?);
    if size.0 == 0 || size.1 == 0 {
        return Err("dimensions must be positive".into());
    }
    Ok(size)
}
fn cpu_seconds() -> Result<f64> {
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: This process-wide CPU clock writes one valid timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut value) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(value.tv_sec as f64 + value.tv_nsec as f64 * 1e-9)
}
#[derive(Serialize, Deserialize)]
struct Summary {
    median_ms: f64,
    p95_ms: f64,
    samples_ms: Vec<f64>,
}
fn summary(samples: Vec<f64>) -> Summary {
    let mut sorted = samples.clone();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    let median = if n % 2 == 0 {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    } else {
        sorted[n / 2]
    };
    Summary {
        median_ms: median,
        p95_ms: sorted[(n * 95).div_ceil(100) - 1],
        samples_ms: samples,
    }
}
#[derive(Serialize, Deserialize)]
struct Timing {
    wall: Summary,
    process_cpu: Summary,
}
#[derive(Default)]
struct Samples {
    wall: Vec<f64>,
    cpu: Vec<f64>,
}
impl Samples {
    fn push(&mut self, wall: f64, cpu: f64) {
        self.wall.push(wall * 1000.0);
        self.cpu.push(cpu * 1000.0);
    }
    fn finish(self) -> Timing {
        Timing {
            wall: summary(self.wall),
            process_cpu: summary(self.cpu),
        }
    }
}
#[derive(Serialize, Deserialize)]
struct Measurement {
    case: String,
    measured_frames: usize,
    referenced_images: usize,
    placements: usize,
    layers: usize,
    encoded_input_bytes_per_frame: [usize; 2],
    parsing: Timing,
    encode_through_submission: Summary,
    gpu_commands: Option<Summary>,
    render_present_gpu_complete: Timing,
    total: Timing,
    memory_after_completion: memory::Memory,
    source_reference_rgb_mae: Vec<f64>,
    preflight_changed_pixels: usize,
    final_image_file: String,
}
#[derive(Serialize, Deserialize)]
struct Run {
    backend: String,
    adapter: String,
    pci_device: String,
    cell: (u32, u32),
    dimensions: (u32, u32),
    native_baseline: Option<f32>,
    image_dimensions: (u32, u32),
    image_rgba_bytes_each: u64,
    source: String,
    completion_boundary: String,
    frames: usize,
    warmup: usize,
    memory_after_init: memory::Memory,
    workloads: Vec<Measurement>,
}
fn child(args: &Args, name: &str) -> Result<()> {
    let mut backend = backend::Backend::new(args, name)?;
    let cell = backend.cell();
    let dimensions = (COLUMNS * cell.0, ROWS * cell.1);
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
    let mut view = session.view()?;
    let fixture = workload::Fixture::new(args.image_size);
    let pci = memory::pci_device(&args.node)?;
    let initial_memory = memory::memory()?;
    initial_memory.require_device(&pci)?;
    let mut run = Run {
        backend: name.into(), adapter: backend.identity().into(), pci_device: pci.clone(), cell, dimensions,
        native_baseline: backend.baseline(), image_dimensions: args.image_size,
        image_rgba_bytes_each: u64::from(args.image_size.0) * u64::from(args.image_size.1) * 4,
        source: "deterministic full-size RGBA gradient/checker rasters; two RGB variants; alpha 128/255".into(),
        completion_boundary: "feed -> render -> offscreen presentation -> blocking GPU fence; no timed readback; not GPU timestamp duration".into(),
        frames: args.frames, warmup: args.warmup, memory_after_init: initial_memory, workloads: Vec::new(),
    };
    for case in workload::CASES {
        session.feed(fixture.setup(case).as_bytes())?;
        backend.frame(&mut view, None)?;
        let updates = [fixture.update(case, 0), fixture.update(case, 1)];
        let mut references = Vec::new();
        let mut previous: Option<Vec<u8>> = None;
        let mut changed = 0;
        // Both variants must produce correct, different output before measuring.
        for variant in 0..2 {
            session.feed(updates[variant].as_bytes())?;
            backend.frame(&mut view, None)?;
            let rgba = backend.read()?;
            references.push(fixture.verify(
                &rgba,
                dimensions,
                cell,
                &view.frame()?.placements,
                case,
                variant,
            )?);
            if let Some(prior) = previous {
                let prior: Vec<u8> = prior;
                changed = rgba
                    .chunks_exact(4)
                    .zip(prior.chunks_exact(4))
                    .filter(|(a, b)| a != b)
                    .count();
                let marker_pixels = cell.0 as usize * cell.1 as usize;
                if changed == 0 || (case != "sparse_reuse" && changed <= marker_pixels) {
                    return Err(format!(
                        "{case}: expected image changes, got only {changed} changed pixels"
                    )
                    .into());
                }
            }
            previous = Some(rgba);
        }
        let mut parsing = Samples::default();
        let mut rendering = Samples::default();
        let mut submissions = Vec::with_capacity(args.frames);
        let mut total = Samples::default();
        // Preflight ends at variant 1; begin with variant 0 so every frame changes.
        for index in 0..args.warmup + args.frames {
            let input = &updates[index % 2];
            let cpu_start = cpu_seconds()?;
            let start = Instant::now();
            session.feed(input.as_bytes())?;
            let parse_wall = start.elapsed().as_secs_f64();
            let parse_cpu = cpu_seconds()? - cpu_start;
            let render_cpu_start = cpu_seconds()?;
            let render_start = Instant::now();
            let submitted = backend.frame(&mut view, index.checked_sub(args.warmup))?;
            let render_wall = render_start.elapsed().as_secs_f64();
            let cpu_end = cpu_seconds()?;
            let total_wall = start.elapsed().as_secs_f64();
            if index >= args.warmup {
                submissions.push(submitted);
                parsing.push(parse_wall, parse_cpu);
                rendering.push(render_wall, cpu_end - render_cpu_start);
                total.push(total_wall, cpu_end - cpu_start);
            }
        }
        let memory = memory::memory()?;
        memory.require_device(&pci)?;
        let variant = (args.warmup + args.frames - 1) % 2;
        let rgba = backend.read()?;
        let frame = view.frame()?;
        references.push(fixture.verify(
            &rgba,
            dimensions,
            cell,
            &frame.placements,
            case,
            variant,
        )?);
        let file = format!("{name}-{case}.png");
        tiny_skia::Pixmap::from_vec(
            rgba,
            tiny_skia::IntSize::from_wh(dimensions.0, dimensions.1).ok_or("invalid output size")?,
        )
        .ok_or("incorrect readback length")?
        .save_png(args.output.join(&file))?;
        let measurement = Measurement {
            case: case.into(),
            measured_frames: args.frames,
            referenced_images: frame
                .placements
                .iter()
                .map(|p| p.image_id)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            placements: frame.placements.len(),
            layers: frame
                .placements
                .iter()
                .map(|p| p.layer)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            encoded_input_bytes_per_frame: [updates[0].len(), updates[1].len()],
            parsing: parsing.finish(),
            encode_through_submission: summary(submissions),
            gpu_commands: backend.gpu_ms()?,
            render_present_gpu_complete: rendering.finish(),
            total: total.finish(),
            memory_after_completion: memory,
            source_reference_rgb_mae: references,
            preflight_changed_pixels: changed,
            final_image_file: file,
        };
        println!(
            "{name} {case}: total {:.3}/{:.3} ms, render GPU-complete {:.3}/{:.3} ms, render CPU {:.3}/{:.3} ms (median/p95)",
            measurement.total.wall.median_ms,
            measurement.total.wall.p95_ms,
            measurement.render_present_gpu_complete.wall.median_ms,
            measurement.render_present_gpu_complete.wall.p95_ms,
            measurement
                .render_present_gpu_complete
                .process_cpu
                .median_ms,
            measurement.render_present_gpu_complete.process_cpu.p95_ms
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
fn launch(args: &Args, name: &str, matched: Option<&Run>) -> Result<Run> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            "--child",
            name,
            "--frames",
            &args.frames.to_string(),
            "--warmup",
            &args.warmup.to_string(),
            "--image-size",
            &format!("{}x{}", args.image_size.0, args.image_size.1),
            "--font",
            &args.font,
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
    if let Some(egl) = matched {
        command.args([
            "--cell",
            &format!("{}x{}", egl.cell.0, egl.cell.1),
            "--baseline",
            &egl.native_baseline
                .ok_or("missing EGL baseline")?
                .to_string(),
        ]);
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
    print!("{}", String::from_utf8_lossy(&output.stdout));
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || stderr.contains("VUID-") || stderr.contains("Validation Error") {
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
        return child(&args, name);
    }
    let egl = launch(&args, "egl", None)?;
    let wgpu = launch(&args, "wgpu", Some(&egl))?;
    if egl.pci_device != wgpu.pci_device
        || egl.cell != wgpu.cell
        || egl.dimensions != wgpu.dimensions
    {
        return Err("backend GPU or geometry mismatch".into());
    }
    std::fs::write(
        args.output.join("comparison.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "egl": egl, "wgpu": wgpu,
            "caveats": ["CPU is process-wide, across all threads", "Wall duration ends at GPU completion, not GPU-only timestamps", "PNG verification and base64 encoding are outside measurement", "RSS/DRM memory include host input buffers, driver allocations and prior untimed diagnostic allocation; backend processes are isolated", "Workloads share a process per backend, so memory can retain earlier allocations", "Offscreen targets are not display scanout", "WGPU uses one native image texture per image ID and repeated sampled composition; EGL is the native Ghostty renderer"]
        }))?,
    )?;
    println!(
        "GPU={} cell={}x{}; {}",
        egl.pci_device,
        egl.cell.0,
        egl.cell.1,
        args.output.join("comparison.json").display()
    );
    Ok(())
}
