//! Scaled view, scrollback, journal recovery and reclamation baseline.
//! Build with `--features recording`; Linux process metrics require shared-io.
#[path = "pty_scale/metrics.rs"]
mod metrics;

fn main() -> terminal_engine::Result<()> {
    use metrics::{Metrics, Resources, Usage};
    use std::{hint::black_box, time::Instant};
    use terminal_engine::{Result, Session, SessionOptions, recording};

    let mut args = std::env::args().skip(1);
    let mut next = |default: usize| -> Result<usize> {
        let value = args
            .next()
            .map(|value| value.parse::<usize>().map_err(|_| "invalid work count"))
            .transpose()?
            .unwrap_or(default);
        if value == 0 {
            return Err("work counts must be positive".into());
        }
        Ok(value)
    };
    let cycles = next(3)?;
    let lines = next(512)?;
    let views = next(4)?;
    let per_cycle = match args.next().as_deref() {
        None => false,
        Some("--per-cycle") if args.next().is_none() => true,
        _ => return Err("usage: session_perf [cycles] [lines] [views] [--per-cycle]".into()),
    };
    let trim = metrics::trim_requested()?;
    let history_limit = lines.checked_add(24).ok_or("line count overflow")?;
    let options = SessionOptions {
        scrollback_max_lines: Some(history_limit),
        event_retention: Some(0),
        ..Default::default()
    };
    let block = b"baseline needle: compile source/main.rs status=ok\r\n";
    let directory = tempfile::tempdir()?;
    let mut metrics = Metrics::default();
    let sample_capacity = if per_cycle { 1 } else { cycles };
    let mut feed_samples = Vec::with_capacity(sample_capacity);
    let mut search_samples = Vec::with_capacity(sample_capacity);
    let mut recovery_samples = Vec::with_capacity(sample_capacity);
    for cycle in 0..cycles {
        if cycle == 0 || per_cycle {
            metrics.number("schema_version", 1);
            metrics.number("cycles", cycles as f64);
            metrics.number("lines", lines as f64);
            metrics.number("views", views as f64);
            metrics.number("malloc_trim", u32::from(trim));
            metrics.resources("baseline", Resources::read()?);
        }
        let prefix = if per_cycle {
            metrics.number("endurance_cycle", cycle as f64);
            "cycle".to_owned()
        } else {
            format!("cycle_{cycle}")
        };
        let before = Usage::read()?;
        let start = Instant::now();
        {
            let mut session = Session::replay(options.clone())?;
            let mut observers = (0..views)
                .map(|_| session.view())
                .collect::<Result<Vec<_>>>()?;
            let path = directory.path().join(format!("cycle-{cycle}.journal"));
            let durable_start = Instant::now();
            // Admit the complete bounded burst plus its stop frame. The default
            // 128-frame queue measures disk backpressure instead at larger sizes.
            session.start_durable_recording(
                &path,
                recording::JournalOptions {
                    max_pending_frames: lines + 1,
                    ..Default::default()
                },
            )?;
            metrics.duration(
                &format!("{prefix}_durable_start_us"),
                durable_start.elapsed(),
            );
            let feed = Instant::now();
            for _ in 0..lines {
                session.feed(block)?;
            }
            feed_samples.push(feed.elapsed());
            let expected = session.read("screen", "plain")?;
            let capture = Instant::now();
            for observer in &mut observers {
                assert_eq!(observer.read("screen", "plain")?, expected);
                black_box(observer.frame()?);
            }
            metrics.duration(&format!("{prefix}_view_capture_us"), capture.elapsed());
            let search = Instant::now();
            let found = observers[0].search("needle", None)?;
            search_samples.push(search.elapsed());
            assert_eq!(found.total_matches, lines);
            metrics.number("search_matches", found.total_matches as f64);
            let durable_stop = Instant::now();
            session.stop_stream()?;
            metrics.duration(&format!("{prefix}_durable_stop_us"), durable_stop.elapsed());
            let encoded = std::fs::read(&path)?;
            metrics.number("journal_bytes", encoded.len() as f64);
            metrics.resources(&format!("{prefix}_loaded"), Resources::read()?);
            let recovery = Instant::now();
            // A torn final stop frame must retain all complete output frames.
            let recovered = recording::JournalRecovery::read(
                &encoded[..encoded.len() - 1],
                recording::JournalReadLimits::default(),
            )?;
            assert_eq!(recovered.status, recording::RecoveryStatus::IncompleteTail);
            let mut playback = recording::Playback::new(recovered.recording, options.clone())?;
            playback.seek(playback.duration())?;
            recovery_samples.push(recovery.elapsed());
            assert_eq!(playback.session().read("screen", "plain")?, expected);
            std::fs::remove_file(path)?;
        }
        metrics.usage(&prefix, before, Usage::read()?, start.elapsed());
        metrics.released(&format!("{prefix}_released"), trim)?;
        if per_cycle {
            metrics.latencies("recorded_feed", &mut feed_samples);
            metrics.latencies("scrollback_search", &mut search_samples);
            metrics.latencies("torn_journal_recovery", &mut recovery_samples);
            std::mem::take(&mut metrics).print()?;
            feed_samples.clear();
            search_samples.clear();
            recovery_samples.clear();
        }
    }
    if per_cycle {
        return Ok(());
    }
    metrics.latencies("recorded_feed", &mut feed_samples);
    metrics.latencies("scrollback_search", &mut search_samples);
    metrics.latencies("torn_journal_recovery", &mut recovery_samples);
    metrics.resources("final", Resources::read()?);
    metrics.print()
}
