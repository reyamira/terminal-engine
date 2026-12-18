//! Real hardware lifecycle, resize, loss recovery, and explicit-sync stress.
#[path = "../vulkan/diagnostic.rs"]
mod diagnostic;
mod export;
mod lifecycle;
mod resources;
#[path = "../vulkan/sample.rs"]
mod sample;

use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};
use terminal_engine::{
    EglDevice, Session, SessionOptions,
    dmabuf::vulkan,
    wgpu_renderer::{GpuResources, RenderOptions, wgpu},
};

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Workload {
    All,
    Portable,
    Egl,
    Export,
    Loss,
}
impl Workload {
    fn portable(self) -> bool {
        matches!(self, Self::All | Self::Portable)
    }
    fn egl(self) -> bool {
        matches!(self, Self::All | Self::Egl)
    }
    fn export(self) -> bool {
        matches!(self, Self::All | Self::Export)
    }
    fn loss(self) -> bool {
        matches!(self, Self::All | Self::Loss)
    }
}

#[derive(Debug, serde::Serialize)]
struct Args {
    node: PathBuf,
    workload: Workload,
    batches: usize,
    warmup: usize,
    rounds: usize,
    views: usize,
    resize_steps: usize,
    export_batches: usize,
    slots: usize,
    deadline_secs: u64,
    rss_growth_mib: u64,
    vram_growth_mib: u64,
    fd_growth: usize,
    output: PathBuf,
}
impl Args {
    fn parse() -> Result<Self> {
        let values: Vec<_> = std::env::args().skip(1).collect();
        if values
            .iter()
            .any(|value| value == "--help" || value == "-h")
        {
            println!(
                "gpu_stability [--workload all|portable|egl|export|loss] [--extended] [--drm-node PATH] [--batches N] [--warmup-batches N] [--rounds N] [--views N] [--resize-steps N] [--export-batches N] [--slots N] [--deadline-secs N] [--rss-growth-mib N] [--vram-growth-mib N] [--fd-growth N] [--output PATH]\nDefaults: workload=all batches=4 warmup-batches=1 rounds=1 views=2 resize-steps=4 export-batches=2 slots=3 deadline-secs=120 rss-growth-mib=64 vram-growth-mib=64 fd-growth=0.\n--extended: batches=100 warmup-batches=5 rounds=4 views=4 resize-steps=12 export-batches=8 deadline-secs=1800. Explicit options override the preset.\nIsolated workloads create only their required devices. Stage records distinguish live workload owners, released batch owners, and released devices. Resource limits compare quiescent batch samples with the warmup high-water."
            );
            std::process::exit(0);
        }
        let extended = values.iter().any(|value| value == "--extended");
        let mut args = Self {
            node: "/dev/dri/renderD128".into(),
            workload: Workload::All,
            batches: if extended { 100 } else { 4 },
            warmup: if extended { 5 } else { 1 },
            rounds: if extended { 4 } else { 1 },
            views: if extended { 4 } else { 2 },
            resize_steps: if extended { 12 } else { 4 },
            export_batches: if extended { 8 } else { 2 },
            slots: 3,
            deadline_secs: if extended { 1800 } else { 120 },
            rss_growth_mib: 64,
            vram_growth_mib: 64,
            fd_growth: 0,
            output: "target/gpu-stability/report.jsonl".into(),
        };
        let mut input = values.iter();
        while let Some(key) = input.next() {
            if key == "--extended" {
                continue;
            }
            let value = input
                .next()
                .ok_or_else(|| format!("missing value for {key}"))?;
            match key.as_str() {
                "--drm-node" => args.node = value.into(),
                "--workload" => {
                    args.workload = match value.as_str() {
                        "all" => Workload::All,
                        "portable" => Workload::Portable,
                        "egl" => Workload::Egl,
                        "export" => Workload::Export,
                        "loss" => Workload::Loss,
                        _ => return Err(format!("unknown workload: {value}").into()),
                    }
                }
                "--batches" => args.batches = value.parse()?,
                "--warmup-batches" => args.warmup = value.parse()?,
                "--rounds" => args.rounds = value.parse()?,
                "--views" => args.views = value.parse()?,
                "--resize-steps" => args.resize_steps = value.parse()?,
                "--export-batches" => args.export_batches = value.parse()?,
                "--slots" => args.slots = value.parse()?,
                "--deadline-secs" => args.deadline_secs = value.parse()?,
                "--rss-growth-mib" => args.rss_growth_mib = value.parse()?,
                "--vram-growth-mib" => args.vram_growth_mib = value.parse()?,
                "--fd-growth" => args.fd_growth = value.parse()?,
                "--output" => args.output = value.into(),
                _ => return Err(format!("unknown option: {key}").into()),
            }
        }
        if args.warmup == 0
            || args.batches < args.warmup.saturating_add(3)
            || args.rounds == 0
            || args.views < 2
            || args.resize_steps < 2
            || args.export_batches < 2
            || args.slots < 2
            || args.deadline_secs == 0
            || args.deadline_secs > 86_400
            || args.slots > 64
            || args.views > 64
        {
            return Err("require warmup >= 1, batches >= warmup + 3, rounds >= 1, views/resize-steps/export-batches/slots >= 2, views/slots <= 64, deadline-secs in 1..=86400".into());
        }
        Ok(args)
    }
}

struct Deadline(Instant);
impl Deadline {
    fn remaining(&self) -> Result<Duration> {
        self.0
            .checked_duration_since(Instant::now())
            .ok_or_else(|| "stability deadline expired".into())
    }
    fn finish(&self, device: &wgpu::Device) -> Result<()> {
        device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(self.remaining()?),
        })?;
        Ok(())
    }
}

fn session(cell: (u32, u32)) -> Result<Session> {
    Ok(Session::replay({
        let mut options: SessionOptions = Default::default();
        options.columns = 40;
        options.rows = 8;
        options.cell_width = cell.0;
        options.cell_height = cell.1;
        options.shell_integration = false;
        options
    })?)
}

fn update(session: &mut Session, cell: (u32, u32), step: usize) -> Result<(u32, u32)> {
    let (columns, rows) = [(40, 8), (80, 24), (23, 5), (96, 30)][step % 4];
    session.resize(columns, rows, cell.0, cell.1)?;
    // Full-screen background changes expose stale resized regions and cached views.
    session.feed(format!("\x1b[?25l\x1b[48;2;{};32;48m\x1b[2J\x1b[HSTABILITY {step:08} λ 中\x1b[2;1H\x1b[48;2;25;49;200m BLUE \x1b[0m", if step % 2 == 0 {201} else {150}).as_bytes())?;
    Ok((columns * cell.0, rows * cell.1))
}

fn colored(pixels: &[u8]) -> Result<()> {
    if pixels.is_empty()
        || !pixels.chunks_exact(4).any(|p| p[0] != p[1] || p[1] != p[2])
        || !pixels.chunks_exact(4).any(|p| p != &pixels[..4])
    {
        return Err("rendered output has no colored content".into());
    }
    Ok(())
}

fn run() -> Result<()> {
    let args = Args::parse()?;
    let start = Instant::now();
    let deadline = Deadline(start + Duration::from_secs(args.deadline_secs));
    // A single deadline also bounds native EGL calls, which have no timeout API.
    // The channel cancels this watchdog; it does not poll application state.
    let (cancel, watchdog) = mpsc::channel::<()>();
    let limit = deadline.remaining()?;
    let guard = std::thread::spawn(move || {
        if watchdog.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
            eprintln!("gpu_stability: hard deadline expired; terminating blocked GPU work");
            std::process::exit(124);
        }
    });
    let result = (|| -> Result<()> {
        let mut report = resources::Report::new(&args)?;
        report.stage(
            None,
            "before_devices",
            resources::Snapshot::released(&args.node)?,
        )?;
        let egl = if args.workload.egl() {
            Some(EglDevice::new(
                args.node.to_str().ok_or("DRM path is not UTF-8")?,
            )?)
        } else {
            None
        };
        let producer = if args.workload.portable() || args.workload.export() {
            let adapter = pollster::block_on(vulkan::adapter(&args.node))?;
            let identity = adapter.get_info();
            if identity.device_type == wgpu::DeviceType::Cpu
                || identity.backend != wgpu::Backend::Vulkan
            {
                return Err(format!("WGPU is not a hardware Vulkan adapter: {identity:?}").into());
            }
            println!("wgpu={identity:?}");
            drop(adapter);
            let (device, queue) = pollster::block_on(vulkan::explicit_sync_device(&args.node))?;
            let shared = GpuResources::new(&device, &queue);
            shared.install_device_lost_callback();
            Some((device, queue, shared))
        } else {
            None
        };
        let consumer = if args.workload.export() {
            Some(pollster::block_on(vulkan::explicit_sync_device(
                &args.node,
            ))?)
        } else {
            None
        };
        let options = {
            let mut options: RenderOptions = Default::default();
            options.padding = 0;
            options.show_cursor = false;
            options
        };
        for batch in 0..args.batches {
            deadline.remaining()?;
            let before = Instant::now();
            if args.workload.portable() || args.workload.egl() {
                lifecycle::views(
                    &args,
                    egl.as_ref(),
                    producer.as_ref().map(|(_, _, shared)| shared),
                    &options,
                    batch,
                    &deadline,
                    &mut report,
                )?;
                if let Some((device, _, _)) = &producer {
                    deadline.finish(device)?;
                }
                report.stage(
                    Some(batch),
                    "views_released",
                    resources::Snapshot::capture(&args.node)?,
                )?;
            }
            if let (Some((device, queue, shared)), Some((consumer, consumer_queue))) =
                (&producer, &consumer)
            {
                export::batch(
                    &args,
                    device,
                    queue,
                    consumer,
                    consumer_queue,
                    shared,
                    &options,
                    batch,
                    &deadline,
                    &mut report,
                )?;
                deadline.finish(consumer)?;
                deadline.finish(device)?;
                report.stage(
                    Some(batch),
                    "export_released",
                    resources::Snapshot::capture(&args.node)?,
                )?;
            }
            if args.workload.loss() {
                lifecycle::device_loss(&args, &options, &deadline, batch, &mut report)?;
                report.stage(
                    Some(batch),
                    "loss_released",
                    resources::Snapshot::released(&args.node)?,
                )?;
            }
            report.batch(
                batch,
                before.elapsed(),
                resources::Snapshot::released(&args.node)?,
            )?;
        }
        drop(consumer);
        drop(producer);
        if let Some(mut egl) = egl {
            egl.close()?;
        }
        report.stage(
            None,
            "devices_released",
            resources::Snapshot::released(&args.node)?,
        )?;
        report.finish(start.elapsed())?;
        Ok(())
    })();
    drop(cancel);
    guard.join().map_err(|_| "deadline watchdog panicked")?;
    result
}

fn main() {
    if let Err(error) = run() {
        eprintln!("gpu_stability: {error}");
        std::process::exit(1);
    }
}
