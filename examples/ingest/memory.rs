use super::{SAMPLES, SESSIONS, block, load, options};
use std::{hint::black_box, process::Command};
use terminal_engine::{Result, Session};

const CASES: &[&str] = &[
    "idle",
    "loaded",
    "view",
    "views4",
    #[cfg(feature = "recording")]
    "recording",
];

pub(super) fn run() -> Result<()> {
    if !cfg!(target_os = "linux") {
        println!("memory: skipped (RSS sampling requires Linux /proc/self/smaps_rollup)");
        return Ok(());
    }
    println!(
        "memory: median of {SAMPLES} fresh processes/case; {SESSIONS} sessions, 80x24, 256-line cap"
    );
    println!("loaded: 16 blocks/session; view cases materialize 1 or 4 independent views/session");
    println!("baseline: one warm session with one block and frame retained; events disabled");
    println!(
        "KiB/session: RSS is incremental; accounted sums measured source, views and recording"
    );
    println!("accounting is partial, not RSS; allocator and untracked native state can differ");
    let executable = std::env::current_exe()?;
    for case in CASES {
        let mut rss_samples = [0i64; SAMPLES];
        let mut accounted_samples = [0u64; SAMPLES];
        for index in 0..SAMPLES {
            // Never reuse a process or run throughput first: allocator retention
            // would make the cases depend on their order and previous workloads.
            let output = Command::new(&executable)
                .args(["--memory-case", case])
                .output()?;
            if !output.status.success() {
                return Err(format!(
                    "memory case {case} failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
            let stdout = String::from_utf8(output.stdout)?;
            let mut fields = stdout.split_whitespace();
            rss_samples[index] = fields
                .next()
                .and_then(|field| field.strip_prefix("rss_delta_bytes="))
                .ok_or("memory child did not report RSS")?
                .parse::<i64>()
                .map_err(|error| error.to_string())?;
            accounted_samples[index] = fields
                .next()
                .and_then(|field| field.strip_prefix("accounted_bytes="))
                .ok_or("memory child did not report accounting")?
                .parse::<u64>()
                .map_err(|error| error.to_string())?;
            if fields.next().is_some() {
                return Err("unexpected memory child output".into());
            }
        }
        rss_samples.sort_unstable();
        accounted_samples.sort_unstable();
        let divisor = SESSIONS as f64 * 1024.0;
        println!(
            "{case:<12} RSS {:>9.1}  accounted {:>9.1} KiB/session",
            rss_samples[SAMPLES / 2] as f64 / divisor,
            accounted_samples[SAMPLES / 2] as f64 / divisor,
        );
    }
    #[cfg(not(feature = "recording"))]
    println!("recording: skipped (enable recording)");
    Ok(())
}

pub(super) fn sample(case: &str) -> Result<()> {
    if !CASES.contains(&case) {
        return Err(format!("unknown or feature-disabled memory case: {case}").into());
    }
    let bytes = block();
    let mut warm = Session::replay(options())?;
    warm.feed(&bytes)?;
    black_box(warm.frame()?);
    let mut sessions = Vec::with_capacity(SESSIONS);
    let views_per_session = match case {
        "view" => 1,
        "views4" => 4,
        _ => 0,
    };
    let mut views = Vec::with_capacity(SESSIONS * views_per_session);
    let before = rss_bytes()?;
    for _ in 0..SESSIONS {
        let mut session = Session::replay(options())?;
        #[cfg(feature = "recording")]
        if case == "recording" {
            // Keep only the initial checkpoint. A wall-clock checkpoint during
            // setup would change the retained data between samples.
            let mut recording = terminal_engine::recording::Options::default();
            recording.checkpoint_interval = std::time::Duration::from_secs(3600);
            session.start_recording(recording)?;
        }
        let start = views.len();
        for _ in 0..views_per_session {
            views.push(session.view()?);
        }
        if case != "idle" {
            load(&mut session, &bytes)?;
            black_box(session.frame()?);
        }
        for view in &mut views[start..] {
            black_box(view.frame()?);
        }
        sessions.push(session);
    }
    let after = rss_bytes()?;
    let mut accounted = 0u64;
    for session in &sessions {
        // Session accounting includes its live independent views and recorder.
        accounted += session.memory_usage()?.accounted_bytes();
    }
    black_box((&warm, &sessions, &views));
    println!(
        "rss_delta_bytes={} accounted_bytes={accounted}",
        after as i64 - before as i64,
    );
    Ok(())
}

fn rss_bytes() -> Result<u64> {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup")?;
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("Rss:"))
        .ok_or("smaps_rollup does not contain Rss")?;
    let mut fields = line.split_whitespace();
    let kib = fields
        .next()
        .ok_or("smaps_rollup Rss is empty")?
        .parse::<u64>()
        .map_err(|error| error.to_string())?;
    if fields.next() != Some("kB") || fields.next().is_some() {
        return Err("unexpected smaps_rollup Rss unit".into());
    }
    Ok(kib * 1024)
}
