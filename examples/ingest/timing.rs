use super::{BLOCKS, SAMPLES, block, load, options};
use std::{hint::black_box, time::Instant};
use terminal_engine::{FrameDeltaCursor, Result, Session};

// Warm each operation before collecting equal-sized batches. Keep the update
// index continuous, so every changed-row iteration writes a different value.
fn measure(
    label: &str,
    iterations: usize,
    bytes_per_iteration: usize,
    mut operation: impl FnMut(usize) -> Result<usize>,
) -> Result<()> {
    let mut index = 0;
    for _ in 0..4 {
        black_box(operation(index)?);
        index += 1;
    }
    let mut samples = [0.0; SAMPLES];
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..iterations {
            black_box(operation(index)?);
            index += 1;
        }
        *sample = start.elapsed().as_secs_f64();
    }
    samples.sort_unstable_by(f64::total_cmp);
    let seconds = samples[SAMPLES / 2];
    print!(
        "{label:<34} {:>10.1} us/batch ({iterations} ops)  {:>9.3} us/op",
        seconds * 1_000_000.0,
        seconds * 1_000_000.0 / iterations as f64,
    );
    if bytes_per_iteration != 0 {
        let bytes = bytes_per_iteration * iterations;
        print!(
            "  {bytes} bytes  {:.1} MiB/s",
            bytes as f64 / (1024.0 * 1024.0) / seconds,
        );
    }
    println!();
    Ok(())
}

fn row_update(index: usize) -> &'static [u8] {
    if index % 2 == 0 {
        b"\x1b[1;1HA"
    } else {
        b"\x1b[1;1HB"
    }
}

pub(super) fn run() -> Result<()> {
    let bytes = block();
    println!("timing: median of {SAMPLES} batches; 80x24, 256-line cap, events disabled");
    println!("ingestion: {BLOCKS} blocks/batch; observer frames are not captured during ingestion");
    let mut raw = libghostty_vt::Terminal::new(80, 24)?;
    raw.set_scrollback_max_bytes(Some(usize::MAX))?;
    raw.set_scrollback_max_lines(Some(256))?;
    measure("native ingest", BLOCKS, bytes.len(), |_| {
        raw.vt_write(black_box(&bytes));
        Ok(bytes.len())
    })?;

    let mut session = Session::replay(options())?;
    measure("session ingest", BLOCKS, bytes.len(), |_| {
        session.feed(black_box(&bytes))?;
        Ok(bytes.len())
    })?;
    let expected = session.read("screen", "plain")?;
    assert!(expected.contains("compile example"));
    for count in [1, 4] {
        let mut observed = Session::replay(options())?;
        let views = (0..count)
            .map(|_| observed.view())
            .collect::<Result<Vec<_>>>()?;
        measure(
            &format!("session + {count} view(s) ingest"),
            BLOCKS,
            bytes.len(),
            |_| {
                observed.feed(black_box(&bytes))?;
                Ok(bytes.len())
            },
        )?;
        for view in &views {
            assert_eq!(expected, view.read("screen", "plain")?);
        }
        black_box(&views);
    }

    // A fixed loaded state avoids measuring history growth in capture cases.
    let mut session = Session::replay(options())?;
    load(&mut session, &bytes)?;
    measure("frame unchanged", 256, 0, |_| {
        Ok(black_box(session.frame()?).lines.len())
    })?;
    // Put the cursor on the target row before capturing the baseline. Moving
    // it from the bottom also dirties the row it left.
    session.feed(b"\x1b[1;1H")?;
    let mut cursor = FrameDeltaCursor::new();
    assert!(session.frame_delta(&mut cursor)?.is_reset());
    assert!(session.frame_delta(&mut cursor)?.rows.is_empty());
    measure("row delta unchanged", 256, 0, |_| {
        Ok(session.frame_delta(&mut cursor)?.rows.len())
    })?;
    session.feed(b"\x1b[1;1HZ")?;
    assert_eq!(session.frame_delta(&mut cursor)?.rows.len(), 1);
    measure("row delta changed (feed + capture)", 256, 0, |index| {
        session.feed(row_update(index))?;
        Ok(session.frame_delta(&mut cursor)?.rows.len())
    })?;

    for count in [1, 4] {
        let mut source = Session::replay(options())?;
        load(&mut source, &bytes)?;
        source.feed(b"\x1b[1;1H")?;
        let mut views = (0..count)
            .map(|_| source.view())
            .collect::<Result<Vec<_>>>()?;
        let mut cursors = (0..count)
            .map(|_| FrameDeltaCursor::new())
            .collect::<Vec<_>>();
        for (view, cursor) in views.iter_mut().zip(&mut cursors) {
            assert!(view.frame_delta(cursor)?.is_reset());
            assert!(view.frame_delta(cursor)?.rows.is_empty());
        }
        measure(
            &format!("{count} view(s) row delta unchanged"),
            256,
            0,
            |_| {
                let mut rows = 0;
                for (view, cursor) in views.iter_mut().zip(&mut cursors) {
                    rows += view.frame_delta(cursor)?.rows.len();
                }
                Ok(rows)
            },
        )?;
        source.feed(b"\x1b[1;1HZ")?;
        for (view, cursor) in views.iter_mut().zip(&mut cursors) {
            assert_eq!(view.frame_delta(cursor)?.rows.len(), 1);
        }
        measure(
            &format!("{count} view(s) delta changed (+1 feed)"),
            256,
            0,
            |index| {
                source.feed(row_update(index))?;
                let mut rows = 0;
                for (view, cursor) in views.iter_mut().zip(&mut cursors) {
                    rows += view.frame_delta(cursor)?.rows.len();
                }
                Ok(rows)
            },
        )?;
    }

    let mut session = Session::replay(options())?;
    load(&mut session, &bytes)?;
    let snapshot = session.snapshot()?;
    println!("snapshot: {} native bytes", snapshot.len());
    measure("native snapshot capture", 16, 0, |_| {
        Ok(black_box(session.snapshot()?).len())
    })?;
    measure("native snapshot restore", 16, snapshot.len(), |_| {
        let restored = Session::restore(black_box(&snapshot), options())?;
        black_box(&restored);
        Ok(snapshot.len())
    })?;
    let restored = Session::restore(&snapshot, options())?;
    assert_eq!(
        session.read("screen", "plain")?,
        restored.read("screen", "plain")?
    );

    #[cfg(feature = "recording")]
    recording(&bytes)?;
    #[cfg(not(feature = "recording"))]
    println!("recording: skipped (enable recording)");
    #[cfg(feature = "persistence")]
    checkpoints(&session, &snapshot)?;
    #[cfg(not(feature = "persistence"))]
    println!("checkpoint: skipped (enable persistence)");
    #[cfg(feature = "recognition")]
    recognition()?;
    #[cfg(not(feature = "recognition"))]
    println!("content recognition: skipped (enable recognition)");
    Ok(())
}

#[cfg(feature = "recording")]
fn recording(bytes: &[u8]) -> Result<()> {
    let mut session = Session::replay(options())?;
    let mut recording = terminal_engine::recording::Options::default();
    recording.checkpoint_interval = std::time::Duration::from_secs(3600);
    session.start_recording(recording)?;
    measure("session + recording ingest", BLOCKS, bytes.len(), |_| {
        session.feed(black_box(bytes))?;
        Ok(bytes.len())
    })?;
    black_box(session.stop_recording().expect("recording is active"));
    Ok(())
}

#[cfg(feature = "persistence")]
fn checkpoints(session: &Session, snapshot: &[u8]) -> Result<()> {
    use terminal_engine::persistence::{Checkpoint, Metadata, Options, RecoveredSnapshot};
    let settings = Options::default();
    let metadata = Metadata::capture(session, 0);
    let checkpoint = Checkpoint::encode(snapshot, metadata.clone(), None, &settings)
        .map_err(|error| error.to_string())?;
    println!(
        "checkpoint: full zlib, {} encoded bytes",
        checkpoint.as_bytes().len()
    );
    measure("checkpoint encode (full zlib)", 8, snapshot.len(), |_| {
        let encoded = Checkpoint::encode(black_box(snapshot), metadata.clone(), None, &settings)
            .map_err(|error| error.to_string())?;
        Ok(black_box(encoded).as_bytes().len())
    })?;
    measure(
        "checkpoint decode + restore",
        8,
        checkpoint.as_bytes().len(),
        |_| {
            let decoded =
                RecoveredSnapshot::decode(black_box(checkpoint.as_bytes()), None, &settings.limits)
                    .map_err(|error| error.to_string())?;
            let restored = decoded
                .restore(options())
                .map_err(|error| error.to_string())?;
            black_box(&restored);
            Ok(decoded.native_snapshot().len())
        },
    )?;
    let decoded = RecoveredSnapshot::decode(checkpoint.as_bytes(), None, &settings.limits)
        .map_err(|error| error.to_string())?;
    let restored = decoded
        .restore(options())
        .map_err(|error| error.to_string())?;
    assert_eq!(
        session.read("screen", "plain")?,
        restored.read("screen", "plain")?
    );
    Ok(())
}

#[cfg(feature = "recognition")]
fn recognition() -> Result<()> {
    use terminal_engine::recognition::recognize_text;
    let text = concat!(
        "https://example.com/build/42 src/main.rs:18:7: error: failed\n",
        "File \"/tmp/example.py\", line 42\n",
        "peer 192.0.2.1:443 commit abcdef1234567890\n",
    )
    .repeat(16);
    assert!(!recognize_text(&text).is_empty());
    measure("recognize text", 32, text.len(), |_| {
        Ok(black_box(recognize_text(black_box(&text))).len())
    })?;
    let mut session = Session::replay(options())?;
    session.feed(b"https://example.com/build/42\r\n")?;
    assert!(session.detect_at(8, 0)?.is_some());
    measure("detect content at cell", 128, 0, |_| {
        Ok(usize::from(black_box(session.detect_at(8, 0)?).is_some()))
    })
}
