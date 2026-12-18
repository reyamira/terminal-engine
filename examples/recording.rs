//! Capture synthetic output, serialize it, and seek without starting a process.
use terminal_engine::{
    Session, SessionOptions,
    recording::{Event, Options, Playback, Recording, RetentionLimits},
};

fn main() -> terminal_engine::Result<()> {
    let options = {
        let mut options: SessionOptions = Default::default();
        options.columns = 48;
        options.rows = 4;
        options
    };
    let mut session = Session::replay(options.clone())?;
    // Output and initial snapshots can contain secrets, even with input disabled.
    session.start_recording_with_limits(
        Options::default(),
        RetentionLimits {
            max_events: 64,
            max_heap_bytes: 8 * 1024 * 1024,
        },
    )?;
    session.feed(b"\x1b[?25lfirst frame\r\n")?;
    let first = session.read("screen", "plain")?;
    session.resize(52, 4, 8, 16)?;
    session.feed(b"\x1b[32mrecorded output\x1b[0m\r\n")?;
    let expected = session.read("screen", "plain")?;
    let recording = session.stop_recording().ok_or("missing recording")?;
    if recording.retention_stop_reason().is_some() {
        return Err("recording exceeded its retention limit".into());
    }
    assert!(
        !recording
            .events()
            .iter()
            .any(|event| matches!(event.kind, Event::Input { .. }))
    );
    let bytes = recording.to_json()?;
    // Only decode our own trusted native recording. Use asciicast for untrusted input.
    let restored = Recording::from_json(&bytes)?;
    let first_output = restored
        .events()
        .iter()
        .find(|event| matches!(event.kind, Event::Output { .. }))
        .ok_or("missing output event")?
        .at;
    let mut playback = Playback::new(restored, options)?;
    playback.seek(playback.duration())?;
    assert_eq!(playback.session().read("screen", "plain")?, expected);
    assert!(playback.session().intelligence().replay);
    playback.seek(first_output)?;
    assert_eq!(playback.session().read("screen", "plain")?, first);
    playback.seek(playback.duration())?;
    println!(
        "recorded {} events, {} JSON bytes; backward/forward seek matched",
        playback.recording().events().len(),
        bytes.len()
    );
    println!("{}", playback.session().read("screen", "plain")?);
    Ok(())
}
