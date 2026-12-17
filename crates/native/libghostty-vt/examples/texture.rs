//! Present a public Terminal into a shared EGL GPU target, without Gizmo.
//! This is surfaceless composition, not a desktop window or remote transport.
use libghostty_vt::{RenderState, Terminal, offscreen::GpuRenderer};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut gpu = GpuRenderer::new("monospace", 14.0)?;
    println!("{}", gpu.graphics_info()?);
    let metrics = gpu.metrics();
    let mut terminal = Terminal::new(48, 6)?;
    terminal.resize(48, 6, metrics.width, metrics.height)?;
    terminal.vt_write(
        "\x1b[36mIndependent Ghostty texture\x1b[0m\r\n┌───┐  café 😀\r\n└───┘".as_bytes(),
    );
    let mut state = RenderState::new()?;
    let mut host = gpu.create_host()?;
    {
        let mut frame = gpu
            .render(&mut terminal, &mut state, false, 1)?
            .ok_or("missing first frame")?;
        assert_ne!(frame.info().texture, 0);
        host.present(&mut frame)?;
        frame.release()?;
    }
    assert_eq!(gpu.stats()?.readbacks, 0);
    assert_eq!(host.diagnostic_readbacks(), 0);
    // Explicit proof readback is separate from the texture presentation path.
    let pixels = host.readback()?;
    assert_eq!(
        (pixels.width, pixels.height),
        (48 * metrics.width, 6 * metrics.height)
    );
    assert!(
        pixels
            .data
            .chunks_exact(4)
            .any(|pixel| pixel != &pixels.data[..4])
    );
    println!(
        "presentations={} producer_readbacks={} diagnostic_readbacks={}",
        host.presentations(),
        gpu.stats()?.readbacks,
        host.diagnostic_readbacks()
    );
    host.close()?;
    gpu.close()?;
    Ok(())
}
