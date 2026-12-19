use super::{Args, COLUMNS, ROWS, Result, Run, fixtures};
use serde::Serialize;

pub fn pixels(rect: [u32; 4], cell: (u32, u32)) -> [u32; 4] {
    [
        rect[0] * cell.0,
        rect[1] * cell.1,
        rect[2] * cell.0,
        rect[3] * cell.1,
    ]
}

pub fn changed(a: &[u8], b: &[u8], width: u32, rect: [u32; 4]) -> usize {
    let mut count = 0;
    for y in rect[1]..rect[3] {
        for x in rect[0]..rect[2] {
            let offset = ((y * width + x) * 4) as usize;
            if a[offset..offset + 4] != b[offset..offset + 4] {
                count += 1;
            }
        }
    }
    count
}

#[derive(Serialize)]
struct Metrics {
    pixels: usize,
    // Composite straight-alpha pixels over both black and white. This measures
    // visible error without treating undefined RGB under zero alpha as ink.
    composite_mae_255: f64,
    composite_p95_255: u16,
    composite_max_255: u16,
    pixels_over_8_fraction: f64,
    alpha_mae_255: f64,
}

fn metrics(a: &[u8], b: &[u8], width: u32, rect: [u32; 4]) -> Metrics {
    let mut errors = [0usize; 256];
    let mut total = 0u64;
    let mut alpha_error = 0u64;
    let mut pixels_over_8 = 0;
    let count = ((rect[2] - rect[0]) * (rect[3] - rect[1])) as usize;
    for y in rect[1]..rect[3] {
        for x in rect[0]..rect[2] {
            let offset = ((y * width + x) * 4) as usize;
            let (a, b) = (&a[offset..offset + 4], &b[offset..offset + 4]);
            let mut maximum = 0;
            for background in [0u32, 255] {
                for channel in 0..3 {
                    let composite = |pixel: &[u8]| {
                        (u32::from(pixel[channel]) * u32::from(pixel[3])
                            + background * (255 - u32::from(pixel[3]))
                            + 127)
                            / 255
                    };
                    let error = composite(a).abs_diff(composite(b)) as usize;
                    total += error as u64;
                    errors[error] += 1;
                    maximum = maximum.max(error);
                }
            }
            pixels_over_8 += usize::from(maximum > 8);
            alpha_error += u64::from(a[3].abs_diff(b[3]));
        }
    }
    let mut cumulative = 0;
    let p95 = errors
        .iter()
        .position(|n| {
            cumulative += n;
            cumulative * 100 >= count * 6 * 95
        })
        .unwrap_or(0);
    Metrics {
        pixels: count,
        composite_mae_255: total as f64 / (count * 6) as f64,
        composite_p95_255: p95 as u16,
        composite_max_255: errors.iter().rposition(|n| *n > 0).unwrap_or(0) as u16,
        pixels_over_8_fraction: pixels_over_8 as f64 / count as f64,
        alpha_mae_255: alpha_error as f64 / count as f64,
    }
}

#[derive(Serialize)]
struct Comparison {
    case: &'static str,
    stage: &'static str,
    pair: String,
    region: &'static str,
    pixel_rect: [u32; 4],
    metrics: Metrics,
}
#[derive(Serialize)]
struct Report<'a> {
    schema_version: u32,
    pixel_format: &'static str,
    metric_definition: &'static str,
    caveats: [&'static str; 3],
    dimensions: (u32, u32),
    runs: &'a [Run],
    comparisons: Vec<Comparison>,
    portable_regions_within_tolerance: bool,
}

pub fn write(args: &Args, runs: &[Run]) -> Result<()> {
    let cell = runs[0].cell;
    if runs
        .iter()
        .any(|run| run.cell != cell || run.baseline != runs[0].baseline)
    {
        return Err("backend geometry does not match EGL".into());
    }
    let dimensions = (COLUMNS * cell.0, ROWS * cell.1);
    let mut comparisons = Vec::new();
    for case in fixtures::CASES {
        for stage in fixtures::STAGES {
            let frames = ["egl", "wgpu", "cpu"]
                .iter()
                .map(|name| {
                    std::fs::read(args.output.join(name).join(format!("{case}-{stage}.rgba")))
                })
                .collect::<std::io::Result<Vec<_>>>()?;
            if frames
                .iter()
                .any(|frame| frame.len() != (dimensions.0 * dimensions.1 * 4) as usize)
            {
                return Err("short saved frame".into());
            }
            for (left, right, pair) in [(0, 1, "egl-wgpu"), (0, 2, "egl-cpu"), (1, 2, "wgpu-cpu")] {
                for (region, rect) in fixtures::REGIONS {
                    let rect = pixels(rect, cell);
                    comparisons.push(Comparison {
                        case,
                        stage,
                        pair: pair.into(),
                        region,
                        pixel_rect: rect,
                        metrics: metrics(&frames[left], &frames[right], dimensions.0, rect),
                    });
                }
            }
        }
    }
    for pair in ["egl-wgpu", "egl-cpu", "wgpu-cpu"] {
        let worst = comparisons
            .iter()
            .filter(|row| {
                row.pair == pair
                    && row.stage == "enabled"
                    && fixtures::exercised_regions(row.case).contains(&row.region)
            })
            .max_by(|a, b| {
                a.metrics
                    .composite_mae_255
                    .total_cmp(&b.metrics.composite_mae_255)
            })
            .unwrap();
        println!(
            "{pair}: largest feature-region MAE {:.3}/255 at {}/{} (p95 {}, alpha MAE {:.3})",
            worst.metrics.composite_mae_255,
            worst.case,
            worst.region,
            worst.metrics.composite_p95_255,
            worst.metrics.alpha_mae_255
        );
    }
    // CPU and WGPU share shaping and raster inputs. Unlike native raster
    // differences, a missing portable glyph is not an accepted backend delta.
    let portable_regions_within_tolerance = comparisons
        .iter()
        .filter(|row| row.pair == "wgpu-cpu")
        .all(|row| row.metrics.composite_max_255 <= 4);
    let report = Report {
        schema_version: 2,
        pixel_format: "top-left straight RGBA8 sRGB; PNGs encode the same frames",
        metric_definition: "RGB channel absolute errors after byte-space compositing over black and white; p95 pools six channel samples/pixel; over-8 counts pixels with any sample >8; alpha error is separate. All metrics use only the named region, without registration or blur.",
        caveats: [
            "Ghostty native FreeType/HarfBuzz and cosmic-text/swash rasterization can differ with matched family, baseline and cell geometry. Fontconfig records primary and charset fallback candidates, not a trace of native glyph faces.",
            "Native sRGB target pixels are unpremultiplied in linear space before sRGB encoding. Faint uses native fixed 0.5 opacity; no unsupported native faint-opacity setting is claimed. Cursor blink is disabled. Held output uses explicit release, not timeout.",
            "Native pixel differences are diagnostic, not a universal parity threshold. CPU/WGPU regions require a maximum composite error of four byte levels. Grapheme marks, feature regions, fresh redraws, held-frame identity, release updates and repeat identity have separate checks.",
        ],
        dimensions,
        runs,
        comparisons,
        portable_regions_within_tolerance,
    };
    std::fs::write(
        args.output.join("metrics.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    if !portable_regions_within_tolerance {
        return Err("CPU/WGPU region error exceeds four byte levels; see metrics.json".into());
    }
    Ok(())
}
