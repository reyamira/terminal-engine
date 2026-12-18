//! Scaled view, scrollback, journal recovery and reclamation baseline.
//! Build with `--features recording`; Linux process metrics require shared-io.
#[path = "pty_scale/metrics.rs"]
mod metrics;

fn main() -> terminal_engine::Result<()> {
    use metrics::{Metrics, Resources, Usage};
    use std::{hint::black_box, time::Instant};
    use terminal_engine::{Result, Session, SessionOptions, recording};

    let mut args = std::env::args().skip(1).peekable();
    if args.peek().is_some_and(|arg| arg == "--journal-comparison") {
        args.next();
        let directory = args
            .next()
            .ok_or("journal comparison requires a directory")?;
        let frames = args
            .next()
            .map(|value| value.parse().map_err(|_| "invalid frame count"))
            .transpose()?
            .unwrap_or(512);
        let payload_bytes = args
            .next()
            .map(|value| value.parse().map_err(|_| "invalid payload size"))
            .transpose()?
            .unwrap_or(256);
        if args.next().is_some() {
            return Err(
                "usage: session_perf --journal-comparison DIRECTORY [frames] [payload_bytes]"
                    .into(),
            );
        }
        return journal_comparison(std::path::Path::new(&directory), frames, payload_bytes);
    }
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
    let mut per_cycle = false;
    let mut durability = recording::JournalDurability::EveryFrame;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--per-cycle" => per_cycle = true,
            "--journal-policy" => {
                durability = match args.next().as_deref() {
                    Some("every-frame") => recording::JournalDurability::EveryFrame,
                    Some("group-commit") => recording::JournalDurability::GroupCommit {
                        max_frames: 64,
                        max_bytes: 256 * 1024,
                    },
                    Some("on-flush") => recording::JournalDurability::OnFlush,
                    _ => return Err("invalid journal policy: every-frame, group-commit, or on-flush".into()),
                };
            }
            _ => return Err("usage: session_perf [cycles] [lines] [views] [--per-cycle] [--journal-policy POLICY]".into()),
        }
    }
    let trim = metrics::trim_requested()?;
    let history_limit = lines.checked_add(24).ok_or("line count overflow")?;
    let options = {
        let mut options: SessionOptions = Default::default();
        options.scrollback_max_lines = Some(history_limit);
        options.event_retention = Some(0);
        options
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
            metrics.number("journal_policy", policy_id(durability));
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
                    durability,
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

fn policy_id(policy: terminal_engine::recording::JournalDurability) -> u32 {
    use terminal_engine::recording::JournalDurability;
    match policy {
        JournalDurability::EveryFrame => 0,
        JournalDurability::GroupCommit { .. } => 1,
        JournalDurability::OnFlush => 2,
    }
}

/// Compare the same bounded burst on a caller-selected filesystem, not `/tmp`.
fn journal_comparison(
    directory: &std::path::Path,
    frames: usize,
    payload_bytes: usize,
) -> terminal_engine::Result<()> {
    use std::time::Instant;
    use terminal_engine::{Session, SessionOptions, recording};
    if frames == 0 || payload_bytes == 0 {
        return Err("journal comparison work counts must be positive".into());
    }
    let pending_frames = frames.checked_add(1).ok_or("frame count overflow")?;
    let pending_bytes = frames
        .checked_mul(
            payload_bytes
                .checked_mul(4)
                .and_then(|bytes| bytes.checked_add(256))
                .ok_or("payload size overflow")?,
        )
        .and_then(|bytes| bytes.checked_add(64 * 1024 * 1024 + 4))
        .ok_or("pending byte count overflow")?;
    let directory = tempfile::tempdir_in(directory)?;
    let mut payload = vec![b'x'; payload_bytes];
    *payload.last_mut().unwrap() = b'\n';
    let options = {
        let mut options: SessionOptions = Default::default();
        options.scrollback_max_lines = Some(32);
        options.event_retention = Some(0);
        options
    };
    let mut metrics = metrics::Metrics::default();
    metrics.number("schema_version", 1);
    metrics.number("journal_comparison", 1);
    metrics.number("journal_frames", frames as f64);
    metrics.number("journal_payload_bytes", payload_bytes as f64);
    for (name, durability) in [
        ("every_frame", recording::JournalDurability::EveryFrame),
        (
            "group_commit",
            recording::JournalDurability::GroupCommit {
                max_frames: 64,
                max_bytes: 256 * 1024,
            },
        ),
        ("on_flush", recording::JournalDurability::OnFlush),
    ] {
        let path = directory.path().join(name);
        let mut session = Session::replay(options.clone())?;
        let start = Instant::now();
        let handle = session.start_durable_recording(
            &path,
            recording::JournalOptions {
                durability,
                max_pending_frames: pending_frames,
                max_pending_bytes: pending_bytes,
                ..Default::default()
            },
        )?;
        let feed = Instant::now();
        for _ in 0..frames {
            session.feed(&payload)?;
        }
        metrics.duration(&format!("{name}_feed_us"), feed.elapsed());
        let flush = Instant::now();
        handle.flush()?;
        metrics.duration(&format!("{name}_flush_us"), flush.elapsed());
        session.stop_stream()?;
        metrics.duration(&format!("{name}_elapsed_us"), start.elapsed());
        let encoded = std::fs::read(path)?;
        metrics.number(&format!("{name}_journal_bytes"), encoded.len() as f64);
        // Each policy must preserve complete frames even with a torn final stop.
        for (bytes, status) in [
            (encoded.as_slice(), recording::RecoveryStatus::Complete),
            (
                &encoded[..encoded.len() - 1],
                recording::RecoveryStatus::IncompleteTail,
            ),
        ] {
            let recovered =
                recording::JournalRecovery::read(bytes, recording::JournalReadLimits::default())?;
            assert_eq!(recovered.status, status);
            let mut playback = recording::Playback::new(recovered.recording, options.clone())?;
            playback.seek(playback.duration())?;
            assert_eq!(
                playback.session().read("screen", "plain")?,
                session.read("screen", "plain")?
            );
        }
    }
    metrics.print()
}
