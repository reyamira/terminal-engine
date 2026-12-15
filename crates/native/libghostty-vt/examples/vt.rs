//! No Session, PTY, graphics library, or application runtime is required.
use libghostty_vt::{RenderState, Terminal, fmt::Formatter};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut terminal = Terminal::new(40, 4)?;
    terminal.vt_write(b"Independent \x1b[32mGhostty\x1b[0m VT\r\n");
    let mut state = RenderState::new()?;
    state.update(&terminal)?;
    let mut buffer = [0; 256];
    let length = Formatter::new(&terminal)?.format_buf(&mut buffer)?;
    let text = std::str::from_utf8(&buffer[..length])?;
    assert!(text.contains("Independent Ghostty VT"));
    println!("{text}");
    Ok(())
}
