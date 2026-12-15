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

pub(super) fn pci_device(node: &Path) -> Result<String> {
    let name = node.file_name().ok_or("invalid DRM node")?;
    let device = fs::canonicalize(Path::new("/sys/class/drm").join(name).join("device"))?;
    Ok(device
        .file_name()
        .ok_or("missing PCI device")?
        .to_string_lossy()
        .into_owned())
}

pub(super) fn font_match(family: &str) -> Result<String> {
    let result = std::process::Command::new("fc-match")
        .args(["--format", "%{family}|%{style}|%{file}|%{index}", family])
        .output()?;
    if !result.status.success() {
        return Err("fc-match failed".into());
    }
    Ok(String::from_utf8(result.stdout)?)
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct DrmClient {
    pci_device: String,
    client_id: String,
    memory_kib: BTreeMap<String, u64>,
}
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Memory {
    rss_kib: u64,
    drm_vram_kib: u64,
    drm_clients: Vec<DrmClient>,
}
impl Memory {
    pub(super) fn require_device(&self, expected: &str) -> Result<()> {
        let mut active = false;
        for client in &self.drm_clients {
            // Enumeration can open other adapters. Only clients with allocated
            // VRAM/GTT count as rendering devices, not those empty probe fds.
            let allocated = client.memory_kib.iter().any(|(key, value)| {
                (key == "drm-memory-vram" || key == "drm-memory-gtt") && *value != 0
            });
            if allocated {
                if client.pci_device != expected {
                    return Err(format!(
                        "GPU mismatch: allocations on {}, expected {expected}",
                        client.pci_device
                    )
                    .into());
                }
                active = true;
            }
        }
        if !active {
            return Err("no allocated DRM fdinfo client proves the requested GPU".into());
        }
        Ok(())
    }
}

pub(super) fn memory() -> Result<Memory> {
    let status = fs::read_to_string("/proc/self/status")?;
    let rss_kib = status
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .ok_or("missing RSS")?;
    let mut clients = BTreeMap::new();
    for entry in fs::read_dir("/proc/self/fdinfo")? {
        let path = entry?.path();
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let values: BTreeMap<_, _> = text
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(k, v)| (k, v.trim()))
            .collect();
        let (Some(pci), Some(id)) = (values.get("drm-pdev"), values.get("drm-client-id")) else {
            continue;
        };
        let mut memory_kib = BTreeMap::new();
        for (key, value) in &values {
            if key.starts_with("drm-memory-") {
                let mut words = value.split_whitespace();
                let number: u64 = words.next().ok_or("missing DRM memory value")?.parse()?;
                if words.next() != Some("KiB") {
                    return Err(
                        format!("unsupported DRM fdinfo memory unit: {key}: {value}").into(),
                    );
                }
                memory_kib.insert((*key).to_string(), number);
            }
        }
        clients.insert(
            ((*pci).to_string(), (*id).to_string()),
            DrmClient {
                pci_device: (*pci).into(),
                client_id: (*id).into(),
                memory_kib,
            },
        );
    }
    let drm_clients: Vec<_> = clients.into_values().collect();
    let drm_vram_kib = drm_clients
        .iter()
        .filter_map(|client| client.memory_kib.get("drm-memory-vram"))
        .sum();
    Ok(Memory {
        rss_kib,
        drm_vram_kib,
        drm_clients,
    })
}

#[derive(Serialize, Deserialize)]
pub(super) struct Measurement {
    case: String,
    completed_frames: usize,
    pub(super) median_ms: f64,
    pub(super) p95_ms: f64,
    pub(super) readback_frames_per_second: f64,
    readback_mib_per_second: f64,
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
            readback_frames_per_second: frames as f64 / wall_seconds,
            readback_mib_per_second: 0.0,
            process_cpu_ms: cpu * 1000.0,
            cpu_ms_per_frame: cpu * 1000.0 / frames as f64,
            input_bytes: bytes,
            wall_seconds,
            latency_ms,
            memory_after_completion: memory,
        }
    }
    pub(super) fn set_frame_bytes(&mut self, bytes: usize) {
        self.readback_mib_per_second =
            self.readback_frames_per_second * bytes as f64 / (1024.0 * 1024.0);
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
    for case in CASES {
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
                "Latency starts before VT feed and ends after blocking readback to CPU-owned RGBA. It includes VT, scene capture, render, GPU completion and pixel normalization.",
                "Throughput is serial completed frames per summed timed frame wall time. No submit-only or display FPS is reported. Warmup and PNG encoding are excluded.",
                "Median uses the midpoint of the central pair for even counts. p95 uses nearest rank; small runs are smoke measurements, not stable performance estimates.",
                "CPU time sums all process threads with CLOCK_PROCESS_CPUTIME_ID within timed frames; no GPU busy-time inference.",
                "DRM VRAM is deduplicated per PCI device/client-id, sampled after init and each workload completion. Samples are not a transient allocation peak. Driver allocations and caches are included.",
                "Same fontconfig family, nominal pixel size, physical cells, colors, opaque background, no padding or cursor. Native baseline is unavailable; WGPU uses the reported configured baseline.",
                "No image alignment or gamma fitting. Native bottom-left RGBA is flipped; WGPU padding/BGRA normalization uses Readback. Opaque sRGB-code bytes are compared as stored.",
                "Different FreeType versus Swash shaping, hinting, fallback, decorations, and blend transfer functions remain part of observed fidelity. No universal fidelity pass threshold is imposed.",
                "Every completed frame checks an input-dependent color marker; missing EGL frames and validation VUID messages fail the run."
            ]
        }))?,
    )?;
    Ok(())
}
