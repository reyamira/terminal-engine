//! Compare direct Ghostty parsing, a session, and a session with one observer.
//! This measures ingestion, not PTY throughput or presentation latency.
use std::time::Instant;
use terminal_engine::{Session, SessionOptions};

fn main() -> Result<(), String> {
    let options = SessionOptions {
        event_retention: Some(0),
        scrollback_max_lines: Some(256),
        ..Default::default()
    };
    let mut session = Session::replay(options.clone())?;
    let mut raw = libghostty_vt::Terminal::new(80, 24).map_err(|e| e.to_string())?;
    raw.set_scrollback_max_bytes(Some(usize::MAX))
        .map_err(|e| e.to_string())?;
    raw.set_scrollback_max_lines(Some(256))
        .map_err(|e| e.to_string())?;
    let mut observed = Session::replay(options)?;
    let view = observed.view()?;
    let block = b"\x1b[34mcompile\x1b[0m example 1234567890\r\n".repeat(112);
    let run =
        |label: &str, consume: &mut dyn FnMut(&[u8]) -> Result<(), String>| -> Result<(), String> {
            for _ in 0..4 {
                consume(&block)?;
            }
            let mut samples = [0; 5];
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..16 {
                    consume(&block)?;
                }
                *sample = start.elapsed().as_micros();
            }
            samples.sort_unstable();
            println!(
                "{label}: {} bytes in {} us (median of 5)",
                block.len() * 16,
                samples[2]
            );
            Ok(())
        };
    run("native", &mut |bytes| {
        raw.vt_write(bytes);
        Ok(())
    })?;
    run("session", &mut |bytes| session.feed(bytes))?;
    run("session + observer", &mut |bytes| observed.feed(bytes))?;
    let screen = session.read("screen", "plain")?;
    assert!(screen.contains("compile example"));
    assert_eq!(screen, view.read("screen", "plain")?);
    Ok(())
}
