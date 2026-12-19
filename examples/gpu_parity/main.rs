//! Matched native Ghostty EGL, WGPU, and CPU visual fixtures on real hardware.
mod backend;
mod composition;
mod fidelity;
mod fixtures;
mod report;

use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
use terminal_engine::headless::Appearance;

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const COLUMNS: u32 = 40;
const ROWS: u32 = 16;

#[derive(Clone)]
struct Args {
    output: PathBuf,
    family: String,
    fallback_families: Vec<String>,
    points: f32,
    node: PathBuf,
    child: Option<String>,
    cell: Option<(u32, u32)>,
    baseline: f32,
}
impl Args {
    fn parse() -> Result<Self> {
        let mut args = Self {
            output: "target/gpu-parity".into(),
            family: "DejaVu Sans Mono".into(),
            fallback_families: Vec::new(),
            points: 12.0,
            node: std::env::var_os("GIZMO_DRM_RENDER_NODE")
                .map(PathBuf::from)
                .unwrap_or_else(|| "/dev/dri/renderD128".into()),
            child: None,
            cell: None,
            baseline: 0.0,
        };
        let mut input = std::env::args().skip(1);
        while let Some(flag) = input.next() {
            if flag == "--help" {
                println!(
                    "gpu_parity [--output DIR] [--font FAMILY] [--fallback FAMILY] [--points 12] [--drm-node /dev/dri/renderD128]\nRuns isolated EGL, WGPU, CPU children. Repeat --fallback to match portable fallback to the native Fontconfig profile. Saves matched straight-alpha PNG/RGBA frames and per-region metrics.json. Native pixel differences are diagnostic. CPU/WGPU regions must match within four byte levels. Missing features, stale updates, or broken held/released output fail the run."
                );
                std::process::exit(0);
            }
            let value = input
                .next()
                .ok_or_else(|| format!("missing value for {flag}"))?;
            match flag.as_str() {
                "--output" => args.output = value.into(),
                "--font" => args.family = value,
                "--fallback" => args.fallback_families.push(value),
                "--points" => args.points = value.parse()?,
                "--drm-node" => args.node = value.into(),
                "--child" => args.child = Some(value),
                "--baseline" => args.baseline = value.parse()?,
                "--cell" => {
                    let (w, h) = value.split_once('x').ok_or("invalid cell size")?;
                    args.cell = Some((w.parse()?, h.parse()?));
                }
                _ => return Err(format!("unknown argument {flag}").into()),
            }
        }
        if !args.points.is_finite() || args.points <= 0.0 {
            return Err("font points must be positive".into());
        }
        if args.child.as_deref().is_some_and(|name| name != "egl")
            && (args.cell.is_none() || args.baseline <= 0.0)
        {
            return Err("child requires EGL metrics".into());
        }
        Ok(args)
    }
}

#[derive(Serialize, Deserialize)]
struct Evidence {
    case: String,
    feature_changed_pixels: Vec<(String, usize)>,
    feature_retained_through_updates: bool,
    semantic_probes_valid: bool,
    pixel_probes: Vec<(String, [u8; 4])>,
    held_identical: bool,
    markers_valid: bool,
    update_changed: bool,
    release_changed: bool,
    repeat_identical: bool,
    composition_restored: bool,
    fresh_identical: bool,
    recovery_identical: Option<bool>,
    scale_roundtrip_identical: Option<bool>,
}
#[derive(Serialize, Deserialize)]
struct Run {
    backend: String,
    identity: String,
    cell: (u32, u32),
    baseline: f32,
    font_family: String,
    font_points: f32,
    fontconfig_match: String,
    portable_fallback_families: Vec<String>,
    fontconfig_file: Option<PathBuf>,
    fontconfig_fallback_matches: Vec<(String, String)>,
    evidence: Vec<Evidence>,
    composition: Option<composition::Proof>,
    graphemes: fidelity::Proof,
    issues: Vec<String>,
}

fn save(path: &Path, rgba: &[u8], dimensions: (u32, u32)) -> Result<()> {
    let mut image =
        tiny_skia::Pixmap::new(dimensions.0, dimensions.1).ok_or("invalid image dimensions")?;
    for (pixel, rgba) in image.pixels_mut().iter_mut().zip(rgba.chunks_exact(4)) {
        *pixel = tiny_skia::ColorU8::from_rgba(rgba[0], rgba[1], rgba[2], rgba[3]).premultiply();
    }
    image.save_png(path.with_extension("png"))?;
    std::fs::write(path.with_extension("rgba"), rgba)?;
    Ok(())
}

fn check_marker(rgba: &[u8], cell: (u32, u32), index: u8) -> bool {
    let offset = ((cell.1 / 2 * COLUMNS * cell.0 + cell.0 / 2) * 4) as usize;
    let expected = [40 + index * 40, 91, 219, 255];
    rgba[offset..offset + 4]
        .iter()
        .zip(expected)
        .all(|(&a, b)| a.abs_diff(b) <= 1)
}

fn sample(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let offset = ((y * width + x) * 4) as usize;
    rgba[offset..offset + 4].try_into().unwrap()
}

fn probes(rgba: &[u8], cell: (u32, u32)) -> Vec<(String, [u8; 4])> {
    [
        ("blank_background", 32 * cell.0, cell.1),
        ("explicit_background", 2 * cell.0, 6 * cell.1),
        ("selection_background", 2 * cell.0, 8 * cell.1),
        ("search_other_background", 2 * cell.0, 10 * cell.1),
        ("search_active_background", 18 * cell.0, 10 * cell.1),
        (
            "cursor_bar_left_edge",
            2 * cell.0 - 1,
            12 * cell.1 + cell.1 / 2,
        ),
        (
            "cursor_center",
            2 * cell.0 + cell.0 / 2,
            12 * cell.1 + cell.1 / 2,
        ),
    ]
    .iter()
    .map(|&(name, x, y)| (name.to_string(), sample(rgba, COLUMNS * cell.0, x, y)))
    .collect()
}

fn valid_probes(case: &str, control: &[u8], enabled: &[u8], cell: (u32, u32)) -> bool {
    let get = |x, y| sample(enabled, COLUMNS * cell.0, x, y);
    let mut valid = true;
    if matches!(case, "transparency" | "cell_transparency" | "combined") {
        valid &= get(32 * cell.0, cell.1)[3] == 140;
        let expected_alpha = if case == "transparency" { 255 } else { 203 };
        valid &= get(2 * cell.0, 6 * cell.1)[3] == expected_alpha;
    }
    if matches!(case, "selection" | "combined") {
        valid &= get(2 * cell.0, 8 * cell.1) == [91, 42, 121, 255];
    }
    if matches!(case, "search" | "combined") {
        valid &= get(2 * cell.0, 10 * cell.1) == [100, 220, 160, 255];
        valid &= get(18 * cell.0, 10 * cell.1) == [255, 155, 70, 255];
    }
    if case == "cursor_bar" {
        let (x, y) = (2 * cell.0 - 1, 12 * cell.1 + cell.1 / 2);
        valid &= get(x, y) != sample(control, COLUMNS * cell.0, x, y);
        valid &= get(x, y)[3] == 255;
    }
    if case == "cursor_block_opaque" {
        valid &= get(2 * cell.0 + cell.0 / 2, 12 * cell.1 + cell.1 / 2) == [125, 211, 252, 255];
    }
    if case == "decoration_contrast" {
        // All seven fixtures start with low-contrast colors. Each isolated
        // decoration must contain bright neutral ink after contrast correction.
        valid &= fixtures::exercised_regions(case).iter().all(|name| {
            let (_, rect) = fixtures::REGIONS
                .iter()
                .find(|(region, _)| region == name)
                .unwrap();
            let rect = report::pixels(*rect, cell);
            (rect[1]..rect[3]).any(|y| {
                (rect[0]..rect[2]).any(|x| {
                    let [r, g, b, a] = get(x, y);
                    let low = r.min(g).min(b);
                    let high = r.max(g).max(b);
                    low > 200 && high - low <= 3 && a == 255
                })
            })
        });
    }
    valid
}

fn child(args: &Args, name: &str) -> Result<()> {
    let mut backend = backend::Backend::new(args, name)?;
    let (cell, baseline) = backend.metrics(args)?;
    let mut args = args.clone();
    args.cell = Some(cell);
    args.baseline = baseline;
    let dimensions = (COLUMNS * cell.0, ROWS * cell.1);
    let directory = args.output.join(name);
    std::fs::create_dir_all(&directory)?;
    let composition = if name == "egl" {
        Some(composition::prove(&mut backend, &args, &directory)?)
    } else {
        None
    };
    let graphemes = fidelity::prove(&mut backend, &args, &directory)?;
    let mut issues = if composition.as_ref().is_none_or(composition::Proof::valid) {
        Vec::new()
    } else {
        vec![
            "composition lost glyphs, changed cell anchors, or differs from shaped terminal text"
                .into(),
        ]
    };
    if !graphemes.valid() {
        issues.push("ordinary text lost marks or changed following cell anchors".into());
    }
    let mut run = Run {
        backend: name.into(),
        identity: backend.identity().into(),
        cell,
        baseline,
        font_family: args.family.clone(),
        font_points: args.points,
        fontconfig_match: Command::new("fc-match")
            .args(["-f", "%{file}\n", &args.family])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default(),
        portable_fallback_families: args.fallback_families.clone(),
        fontconfig_file: std::env::var_os("FONTCONFIG_FILE").map(PathBuf::from),
        fontconfig_fallback_matches: [
            ("wide", "65e5"),
            ("arabic", "0633 0644 0627 0645"),
            ("devanagari", "0915 094d 0937 093f"),
            ("thai", "0e20 0e32 0e29 0e44 0e17 0e22"),
            ("emoji_zwj", "1f469 1f4bb"),
            ("emoji_modifier", "1f44d 1f3fd"),
        ]
        .into_iter()
        .map(|(region, charset)| {
            let output = Command::new("fc-match")
                .args([
                    "-f",
                    "%{family}: %{file}\n",
                    &format!("{}:charset={charset}", args.family),
                ])
                .output()?;
            if !output.status.success() {
                return Err("fc-match failed to describe the fallback profile".into());
            }
            Ok((
                region.to_owned(),
                String::from_utf8(output.stdout)?.trim().to_owned(),
            ))
        })
        .collect::<Result<Vec<_>>>()?,
        evidence: Vec::new(),
        issues,
        composition,
        graphemes,
    };
    for case in fixtures::CASES {
        backend.detach()?;
        let mut session = fixtures::session(cell)?;
        backend.configure(&args, Appearance::default())?;
        let control = backend.capture(&mut session, cell)?;
        save(
            &directory.join(format!("{case}-control")),
            &control,
            dimensions,
        )?;
        backend.configure(&args, fixtures::appearance(case))?;
        fixtures::enable(&mut session, case)?;
        let enabled = backend.capture(&mut session, cell)?;
        save(
            &directory.join(format!("{case}-enabled")),
            &enabled,
            dimensions,
        )?;
        let feature_changed_pixels = fixtures::exercised_regions(case)
            .iter()
            .map(|name| {
                let rect = fixtures::REGIONS
                    .iter()
                    .find(|(region, _)| region == name)
                    .unwrap()
                    .1;
                (
                    (*name).to_string(),
                    report::changed(&control, &enabled, dimensions.0, report::pixels(rect, cell)),
                )
            })
            .collect::<Vec<_>>();
        fixtures::update(&mut session, 1)?;
        let updated = backend.capture(&mut session, cell)?;
        save(
            &directory.join(format!("{case}-updated")),
            &updated,
            dimensions,
        )?;
        // No sleeps: capture while mode 2026 is held, then explicitly release it.
        session.feed(b"\x1b[?2026h")?;
        fixtures::update(&mut session, 2)?;
        let held = backend.capture(&mut session, cell)?;
        save(&directory.join(format!("{case}-held")), &held, dimensions)?;
        session.feed(b"\x1b[?2026l")?;
        let released = backend.capture(&mut session, cell)?;
        save(
            &directory.join(format!("{case}-released")),
            &released,
            dimensions,
        )?;
        let repeat = backend.capture(&mut session, cell)?;
        let composition_restored = if case.starts_with("ime") || case == "combined" {
            let preedit = session.frame()?.preedit.clone();
            session.set_preedit("")?;
            let canceled = backend.capture(&mut session, cell)?;
            session.set_preedit(&preedit)?;
            canceled != released && backend.capture(&mut session, cell)? == released
        } else {
            true
        };
        // Native recovery replaces poisoned renderer resources on the live EGL
        // context. This is not physical device loss or host surface recovery.
        let recovery_identical = if backend.recover()? {
            Some(backend.capture(&mut session, cell)? == released)
        } else {
            None
        };
        let scale_roundtrip_identical =
            if case == "combined" && backend.exercise_scale_changes(&mut session)? {
                Some(backend.capture(&mut session, cell)? == released)
            } else {
                None
            };
        // Rebuild backend state against unchanged source content. Compare all
        // pixels, not only the feature region, with the retained update result.
        backend.detach()?;
        backend.configure(&args, fixtures::appearance(case))?;
        let fresh_identical = backend.capture(&mut session, cell)? == released;
        let update_rect = report::pixels(
            fixtures::REGIONS
                .iter()
                .find(|(name, _)| *name == "update")
                .unwrap()
                .1,
            cell,
        );
        let evidence = Evidence {
            case: case.into(),
            feature_changed_pixels,
            feature_retained_through_updates: fixtures::exercised_regions(case).iter().all(
                |name| {
                    let rect = report::pixels(
                        fixtures::REGIONS
                            .iter()
                            .find(|(region, _)| region == name)
                            .unwrap()
                            .1,
                        cell,
                    );
                    report::changed(&enabled, &updated, dimensions.0, rect) == 0
                        && report::changed(&enabled, &released, dimensions.0, rect) == 0
                },
            ),
            semantic_probes_valid: valid_probes(case, &control, &enabled, cell),
            pixel_probes: probes(&enabled, cell),
            held_identical: held == updated,
            markers_valid: check_marker(&control, cell, 0)
                && check_marker(&enabled, cell, 0)
                && check_marker(&updated, cell, 1)
                && check_marker(&held, cell, 1)
                && check_marker(&released, cell, 2),
            update_changed: report::changed(&enabled, &updated, dimensions.0, update_rect) > 0,
            release_changed: report::changed(&updated, &released, dimensions.0, update_rect) > 0,
            repeat_identical: released == repeat,
            composition_restored,
            fresh_identical,
            recovery_identical,
            scale_roundtrip_identical,
        };
        if evidence
            .feature_changed_pixels
            .iter()
            .any(|(_, count)| *count == 0)
        {
            run.issues.push(format!(
                "{case}: feature has no visible effect in its region"
            ));
        }
        if !evidence.feature_retained_through_updates {
            run.issues.push(format!(
                "{case}: a feature changed during an unrelated update"
            ));
        }
        if !evidence.semantic_probes_valid {
            run.issues
                .push(format!("{case}: a feature's pixel probe failed"));
        }
        if !evidence.held_identical {
            run.issues
                .push(format!("{case}: synchronized output leaked while held"));
        }
        if !evidence.markers_valid || !evidence.update_changed || !evidence.release_changed {
            run.issues.push(format!(
                "{case}: stale output, wrong origin/channels, or missing update"
            ));
        }
        if !evidence.repeat_identical {
            run.issues.push(format!("{case}: unchanged frame changed"));
        }
        if !evidence.composition_restored {
            run.issues.push(format!(
                "{case}: composition cancel/restore left stale output"
            ));
        }
        if !evidence.fresh_identical {
            run.issues.push(format!(
                "{case}: fresh rendering differs from retained output"
            ));
        }
        if evidence.recovery_identical == Some(false) {
            run.issues
                .push(format!("{case}: recovery changed unchanged output"));
        }
        if evidence.scale_roundtrip_identical == Some(false) {
            run.issues
                .push(format!("{case}: DPI roundtrip changed unchanged output"));
        }
        run.evidence.push(evidence);
    }
    backend.close()?;
    std::fs::write(directory.join("run.json"), serde_json::to_vec_pretty(&run)?)?;
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse()?;
    if let Some(name) = &args.child {
        return child(&args, name);
    }
    std::fs::create_dir_all(&args.output)?;
    let executable = std::env::current_exe()?;
    let mut runs = Vec::new();
    for name in ["egl", "wgpu", "cpu"] {
        let mut command = Command::new(&executable);
        command
            .args(["--child", name, "--output"])
            .arg(&args.output)
            .args([
                "--font",
                &args.family,
                "--points",
                &args.points.to_string(),
                "--drm-node",
            ])
            .arg(&args.node);
        for family in &args.fallback_families {
            command.args(["--fallback", family]);
        }
        if let Some(reference) = runs.first() {
            let reference: &Run = reference;
            command.args([
                "--cell",
                &format!("{}x{}", reference.cell.0, reference.cell.1),
                "--baseline",
                &reference.baseline.to_string(),
            ]);
        }
        if !command.status()?.success() {
            return Err(format!("{name} child failed").into());
        }
        runs.push(serde_json::from_slice::<Run>(&std::fs::read(
            args.output.join(name).join("run.json"),
        )?)?);
    }
    report::write(&args, &runs)?;
    let issues = runs
        .iter()
        .flat_map(|run| {
            run.issues
                .iter()
                .map(move |issue| format!("{}: {issue}", run.backend))
        })
        .collect::<Vec<_>>();
    for issue in &issues {
        eprintln!("{issue}");
    }
    println!(
        "Saved matched images and metrics to {}",
        args.output.display()
    );
    if !issues.is_empty() {
        return Err(format!(
            "{} exercise/freshness checks failed; see metrics.json",
            issues.len()
        )
        .into());
    }
    Ok(())
}
