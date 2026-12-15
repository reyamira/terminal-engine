use super::{CASES, Result, Run};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

pub(super) fn cpu_seconds() -> Result<f64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time points to a writable timespec; this clock sums all process threads.
    if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(time.tv_sec as f64 + time.tv_nsec as f64 * 1e-9)
}

#[path = "../gpu_support/memory.rs"]
mod counters;
pub(super) use counters::{Memory, memory, pci_device};

pub(super) fn font_match(family: &str) -> Result<String> {
    let result = std::process::Command::new("fc-match")
        .args(["--format", "%{family}|%{style}|%{file}|%{index}", family])
        .output()?;
    if !result.status.success() {
        return Err("fc-match failed".into());
    }
    Ok(String::from_utf8(result.stdout)?)
}

pub(super) struct FrameSamples {
    latency: Vec<f64>,
    cpu: f64,
    bytes: usize,
}

impl FrameSamples {
    pub(super) fn new(frames: usize) -> Self {
        Self {
            latency: Vec::with_capacity(frames),
            cpu: 0.0,
            bytes: 0,
        }
    }

    pub(super) fn measure(
        &mut self,
        measured: bool,
        bytes: usize,
        frame: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let cpu_start = cpu_seconds()?;
        let start = std::time::Instant::now();
        frame()?;
        let elapsed = start.elapsed().as_secs_f64();
        let cpu = cpu_seconds()? - cpu_start;
        if measured {
            self.latency.push(elapsed);
            self.cpu += cpu;
            self.bytes += bytes;
        }
        Ok(())
    }

    pub(super) fn finish(self, case: &str, memory: Memory) -> Measurement {
        Measurement::new(case, self.latency, self.cpu, self.bytes, memory)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Measurement {
    case: String,
    completed_frames: usize,
    pub(super) median_ms: f64,
    pub(super) p95_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) completed_views_per_second: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gpu_complete_batches_per_second: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    views_per_batch: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) readback_frames_per_second: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    readback_mib_per_second: Option<f64>,
    process_cpu_ms: f64,
    pub(super) cpu_ms_per_frame: f64,
    input_bytes: usize,
    wall_seconds: f64,
    latency_ms: Vec<f64>,
    memory_after_completion: Memory,
}
impl Measurement {
    pub(super) fn new(
        case: &str,
        mut latency: Vec<f64>,
        cpu: f64,
        bytes: usize,
        memory: Memory,
    ) -> Self {
        let wall_seconds = latency.iter().sum::<f64>();
        let frames = latency.len();
        let latency_ms = latency.iter().map(|seconds| seconds * 1000.0).collect();
        latency.sort_by(f64::total_cmp);
        let median = if frames % 2 == 0 {
            (latency[frames / 2 - 1] + latency[frames / 2]) / 2.0
        } else {
            latency[frames / 2]
        };
        let p95 = latency[(frames * 95).div_ceil(100) - 1];
        Self {
            case: case.into(),
            completed_frames: frames,
            median_ms: median * 1000.0,
            p95_ms: p95 * 1000.0,
            completed_views_per_second: None,
            gpu_complete_batches_per_second: None,
            views_per_batch: None,
            readback_frames_per_second: Some(frames as f64 / wall_seconds),
            readback_mib_per_second: Some(0.0),
            process_cpu_ms: cpu * 1000.0,
            cpu_ms_per_frame: cpu * 1000.0 / frames as f64,
            input_bytes: bytes,
            wall_seconds,
            latency_ms,
            memory_after_completion: memory,
        }
    }
    pub(super) fn set_frame_bytes(&mut self, bytes: usize) {
        self.readback_mib_per_second = self
            .readback_frames_per_second
            .map(|fps| fps * bytes as f64 / (1024.0 * 1024.0));
    }
    pub(super) fn set_direct(&mut self, views: usize) {
        let batches = self.completed_frames as f64 / self.wall_seconds;
        self.completed_views_per_second = Some(batches * views as f64);
        self.gpu_complete_batches_per_second = Some(batches);
        self.views_per_batch = Some(views);
        self.readback_frames_per_second = None;
        self.readback_mib_per_second = None;
    }
}

#[derive(Serialize)]
struct Fidelity {
    pixels: usize,
    exact_pixel_percent: f64,
    rgb_mae: f64,
    rgb_rmse: f64,
    rgb_psnr_db: Option<f64>,
    max_channel_error: u8,
    pixels_over_8_percent: f64,
    foreground_union_pixels: usize,
    foreground_union_rgb_mae: f64,
}
fn fidelity<'a>(pairs: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> Result<Fidelity> {
    let mut exact = 0;
    let mut over = 0;
    let mut sum = 0u64;
    let mut squares = 0u64;
    let mut maximum = 0;
    let mut foreground_sum = 0u64;
    let mut foreground = 0;
    let mut pixels = 0;
    for (a, b) in pairs {
        pixels += 1;
        if a[3] != 255 || b[3] != 255 {
            return Err(
                "comparison requires opaque pixels; no implicit premultiplication conversion"
                    .into(),
            );
        }
        let mut pixel_max = 0;
        let is_foreground = a[..3]
            .iter()
            .zip([16, 24, 39])
            .any(|(v, bg)| v.abs_diff(bg) > 2)
            || b[..3]
                .iter()
                .zip([16, 24, 39])
                .any(|(v, bg)| v.abs_diff(bg) > 2);
        if is_foreground {
            foreground += 1;
        }
        for (&a, &b) in a[..3].iter().zip(&b[..3]) {
            let difference = a.abs_diff(b);
            sum += u64::from(difference);
            squares += u64::from(difference).pow(2);
            if is_foreground {
                foreground_sum += u64::from(difference);
            }
            pixel_max = pixel_max.max(difference);
        }
        maximum = maximum.max(pixel_max);
        if pixel_max == 0 {
            exact += 1;
        }
        if pixel_max > 8 {
            over += 1;
        }
    }
    if pixels == 0 {
        return Err("empty fidelity region".into());
    }
    let mse = squares as f64 / (pixels * 3) as f64;
    Ok(Fidelity {
        pixels,
        exact_pixel_percent: 100.0 * exact as f64 / pixels as f64,
        rgb_mae: sum as f64 / (pixels * 3) as f64,
        rgb_rmse: mse.sqrt(),
        rgb_psnr_db: (mse > 0.0).then(|| 10.0 * (255.0 * 255.0 / mse).log10()),
        max_channel_error: maximum,
        pixels_over_8_percent: 100.0 * over as f64 / pixels as f64,
        foreground_union_pixels: foreground,
        foreground_union_rgb_mae: if foreground == 0 {
            0.0
        } else {
            foreground_sum as f64 / (foreground * 3) as f64
        },
    })
}

pub(super) fn compare(output: &Path, egl: &Run, wgpu: &Run) -> Result<()> {
    let mut comparisons = BTreeMap::new();
    let cases: &[&str] = if egl.mode == "direct" {
        &["unicode_graphics"]
    } else {
        &CASES
    };
    for &case in cases {
        let a = fs::read(output.join(format!("egl-{case}.rgba")))?;
        let b = fs::read(output.join(format!("wgpu-{case}.rgba")))?;
        let expected = egl.dimensions.0 as usize * egl.dimensions.1 as usize * 4;
        if a.len() != expected || b.len() != expected {
            return Err("incorrect paired frame dimensions".into());
        }
        let metrics = fidelity(a.chunks_exact(4).zip(b.chunks_exact(4)))?;
        println!(
            "fidelity {case}: RGB MAE={:.3} RMSE={:.3} exact={:.2}% foreground MAE={:.3}",
            metrics.rgb_mae,
            metrics.rgb_rmse,
            metrics.exact_pixel_percent,
            metrics.foreground_union_rgb_mae
        );
        comparisons.insert(case, metrics);
        if case == "unicode_graphics" {
            let width = egl.dimensions.0 as usize;
            let (cw, ch) = (egl.cell.0 as usize, egl.cell.1 as usize);
            let graphics = fidelity(
                a.chunks_exact(4)
                    .zip(b.chunks_exact(4))
                    .enumerate()
                    .filter_map(|(index, pair)| {
                        let (x, y) = (index % width, index / width);
                        ((59 * cw..67 * cw).contains(&x) && (15 * ch..19 * ch).contains(&y))
                            .then_some(pair)
                    }),
            )?;
            println!(
                "fidelity Kitty crop: RGB MAE={:.3} RMSE={:.3} exact={:.2}%",
                graphics.rgb_mae, graphics.rgb_rmse, graphics.exact_pixel_percent
            );
            comparisons.insert("kitty_crop", graphics);
        }
    }
    fs::write(
        output.join("comparison.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "egl": egl, "wgpu": wgpu, "fidelity": comparisons,
            "notes": [
                if egl.mode == "direct" {
                    "Latency starts before feeding every independent Session and ends after all Views render and present to distinct GPU offscreen targets, then synchronized GPU completion. EGL uses RGBA8 pbuffer framebuffer blits and a client-waited GL fence; WGPU uses native RGBA8 texture copies and Device::poll Wait. Both GPU waits have a two-second deadline. No timed readback."
                } else {
                    "Latency starts before VT feed and ends after blocking readback to CPU-owned RGBA. It includes VT, scene capture, render, GPU completion and pixel normalization."
                },
                "Throughput is serial completed batches per summed timed batch wall time, multiplied by Views for views/s in direct mode. No submit-only or display FPS is reported. Warmup and PNG encoding are excluded.",
                "Median uses the midpoint of the central pair for even counts. p95 uses nearest rank; small runs are smoke measurements, not stable performance estimates.",
                "CPU time sums all process threads with CLOCK_PROCESS_CPUTIME_ID within timed frames; no GPU busy-time inference.",
                "DRM VRAM is deduplicated per PCI device/client-id, sampled after init and each workload completion. Samples are not a transient allocation peak. Driver allocations and caches are included.",
                "Same fontconfig family, nominal pixel size, physical cells, colors, opaque background, no padding or cursor. WGPU defaults to EGL's measured physical-pixel baseline from the top; --baseline can override it.",
                "No image alignment or gamma fitting. Native bottom-left RGBA is flipped; WGPU padding/BGRA normalization uses Readback. Opaque sRGB-code bytes are compared as stored.",
                "Different FreeType versus Swash shaping, hinting, fallback, decorations, and blend transfer functions remain part of observed fidelity. No universal fidelity pass threshold is imposed.",
                if egl.mode == "direct" {
                    "Every terminal has an independent Session, one real View, renderer and presentation target. All terminals receive identical updates. WGPU shares one device, queue, pipelines and glyph resources; EGL shares one device/share group and presentation context, with native per-renderer caches. Final unicode_graphics presentation targets are read once per View after all measured workloads and checked against the final input-dependent marker. Fidelity compares the first View. VRAM samples precede every diagnostic readback."
                } else {
                    "Every completed frame checks an input-dependent color marker; missing EGL frames and validation VUID messages fail the run."
                }
            ]
        }))?,
    )?;
    Ok(())
}
