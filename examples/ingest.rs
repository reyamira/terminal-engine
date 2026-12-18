//! Release microbenchmarks, not PTY throughput or presentation latency.
//! Run with `cargo run --release --no-default-features --features session --example ingest`.
//! Add `recording,recognition,persistence` to enable the optional cases.
//! `--timing` skips memory cases; `--memory` runs only fresh-process memory cases.
//! `--memory-case idle|loaded|view|views4|recording` runs one memory sample directly.

#[path = "ingest/memory.rs"]
mod memory;
#[path = "ingest/timing.rs"]
mod timing;

use terminal_engine::{Result, Session, SessionOptions};

const SAMPLES: usize = 5;
const BLOCKS: usize = 16;
const SESSIONS: usize = 16;

fn options() -> SessionOptions {
    {
        let mut options: SessionOptions = Default::default();
        options.columns = 80;
        options.rows = 24;
        options.event_retention = Some(0);
        options.scrollback_max_lines = Some(256);
        options
    }
}

fn block() -> Vec<u8> {
    b"\x1b[34mcompile\x1b[0m example 1234567890\r\n".repeat(112)
}

fn load(session: &mut Session, bytes: &[u8]) -> Result<()> {
    for _ in 0..BLOCKS {
        session.feed(bytes)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some("--memory-case") {
        let case = args.next().ok_or("--memory-case requires a case name")?;
        if args.next().is_some() {
            return Err("unexpected argument after memory case".into());
        }
        return memory::sample(&case);
    }
    if args.next().is_some() {
        return Err("expected only --timing, --memory, or --memory-case CASE".into());
    }
    if matches!(mode.as_deref(), Some("--help" | "-h")) {
        println!("ingest [--timing | --memory | --memory-case idle|loaded|view|views4|recording]");
        println!("Use a release build. Optional features: recording,recognition,persistence.");
        return Ok(());
    }
    if !matches!(mode.as_deref(), None | Some("--timing" | "--memory")) {
        return Err("expected --timing, --memory, or --memory-case CASE".into());
    }
    if cfg!(debug_assertions) {
        eprintln!("warning: use --release for comparable measurements");
    }
    if mode.as_deref() != Some("--memory") {
        timing::run()?;
    }
    if mode.as_deref() != Some("--timing") {
        memory::run()?;
    }
    Ok(())
}
