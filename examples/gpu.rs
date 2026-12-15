//! Headless EGL texture presentation and explicit consumer readback.
//!
//! Native Linux x86_64 GNU only, with EGL/OpenGL 4.3+ and installed fonts:
//! `EGL_PLATFORM=surfaceless cargo run -p terminal-engine --features native-offscreen --example gpu`
//! Add `LIBGL_ALWAYS_SOFTWARE=1` to select Mesa software rendering.
use terminal_engine::{GpuRenderer, Session, SessionOptions};

fn main() -> terminal_engine::Result<()> {
    let mut gpu = GpuRenderer::new("monospace", 14.0)?;
    println!("{}", gpu.graphics_info()?);
    let metrics = gpu.metrics();
    let columns = 48;
    let rows = 6;
    let mut session = Session::replay(SessionOptions {
        columns,
        rows,
        cell_width: metrics.width,
        cell_height: metrics.height,
        shell_integration: false,
        ..SessionOptions::default()
    })?;
    session.feed(b"\x1b[44;97mPublic terminal engine GPU consumer\x1b[0m\r\nHeadless EGL: render -> texture -> readback")?;

    // The consumer uses its own shared EGL context and an offscreen framebuffer.
    let mut host = gpu.create_host()?;
    {
        let mut frame = session
            .render_gpu(&mut gpu)?
            .ok_or("missing first GPU frame")?;
        assert_ne!(frame.info().texture, 0);
        host.present(&mut frame)?;
        frame.release()?;
    }
    assert_eq!(gpu.stats()?.readbacks, 0);
    assert_eq!(host.diagnostic_readbacks(), 0);
    {
        // Readback is diagnostic; normal texture presentation stays on the GPU.
        let pixels = host.readback()?;
        assert_eq!(
            (pixels.width, pixels.height),
            (columns * metrics.width, rows * metrics.height)
        );
        assert!(
            pixels
                .data
                .chunks_exact(4)
                .any(|pixel| pixel != &pixels.data[..4])
        );
        println!(
            "readback={}x{} RGBA8 bytes={}",
            pixels.width,
            pixels.height,
            pixels.data.len()
        );
    }
    println!(
        "presentations={} producer_readbacks={} consumer_readbacks={}",
        host.presentations(),
        gpu.stats()?.readbacks,
        host.diagnostic_readbacks()
    );
    host.close()?;
    gpu.close()?;
    Ok(())
}
