//! Fixture producer: run with the exact crates.io terminal-engine =0.8.0 release.
//! Features: recording, persistence, png; default features disabled.
use std::{
    cell::RefCell,
    io::{self, Write},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};
use terminal_engine::{HostTransport, PtySize, Session, SessionOptions, persistence, recording};

#[derive(Clone, Default)]
struct Buffer(Rc<RefCell<Vec<u8>>>);
impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl HostTransport for Buffer {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}
fn options() -> SessionOptions {
    SessionOptions {
        columns: 24,
        rows: 4,
        cell_width: 8,
        cell_height: 16,
        ..SessionOptions::default()
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = PathBuf::from(std::env::args_os().nth(1).expect("fixture directory"));
    let mut source = Session::replay(options())?;
    source.feed(b"released 0.8 \x1b[3")?;
    let metadata = persistence::Metadata::capture(&source, 8000);
    let full = persistence::Checkpoint::capture(
        &mut source,
        metadata,
        None,
        &persistence::Options::default(),
    )?;
    std::fs::write(output.join("checkpoint-full.bin"), full.as_bytes())?;
    let base = persistence::RecoveredSnapshot::decode(
        full.as_bytes(),
        None,
        &persistence::Limits::default(),
    )?;
    source.feed(b"1mRED\x1b]26;CodeAgent=codex\x1b")?;
    let metadata = persistence::Metadata::capture(&source, 8001);
    let delta = persistence::Checkpoint::capture(
        &mut source,
        metadata,
        Some(&base),
        &persistence::Options::default(),
    )?;
    assert_eq!(delta.descriptor().depth, 1);
    std::fs::write(output.join("checkpoint-delta.bin"), delta.as_bytes())?;

    let mut source = Session::attach(options(), Buffer::default())?;
    source.feed(b"recorded 0.8 \x1b[3")?;
    source.start_recording(recording::Options {
        record_input: true,
        checkpoint_interval: Duration::ZERO,
    })?;
    source.feed(b"1mRED")?;
    source.feed(b"\x1b]26;CodeAgent=codex\x1b")?;
    source.feed(b"\\")?;
    source.send(b"\xff\0private\r")?;
    source.resize(30, 5, 8, 16)?;
    source.finish_attached(7)?;
    source.tick()?;
    let recording = source.stop_recording().expect("recording");
    std::fs::write(output.join("recording.json"), recording.to_json()?)?;

    let mut source = Session::attach(options(), Buffer::default())?;
    source.feed(b"journal 0.8 \x1b[3")?;
    let bytes = Buffer::default();
    let handle = source.start_recording_to(
        bytes.clone(),
        recording::JournalOptions {
            record_input: true,
            record_replies: true,
            ..recording::JournalOptions::default()
        },
    )?;
    source.feed(b"1mRED")?;
    source.send(b"\xff\0private\r")?;
    source.feed(b"\x1b[6n")?;
    handle.marker("released-0.8")?;
    source.resize(30, 5, 8, 16)?;
    source.finish_attached(7)?;
    source.tick()?;
    source.stop_stream()?;
    handle.check()?;
    std::fs::write(output.join("journal.bin"), &*bytes.0.borrow())?;
    Ok(())
}
