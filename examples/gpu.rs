//! Headless EGL texture presentation and explicit consumer readback.
//!
//! Native Linux x86_64 GNU only, with EGL/OpenGL 4.3+ and installed fonts:
//! `EGL_PLATFORM=surfaceless cargo run -p terminal-engine --features native-offscreen --example gpu`
//! Add `LIBGL_ALWAYS_SOFTWARE=1` to select Mesa software rendering.
use std::time::{Duration, Instant};
use terminal_engine::{
    NativeGpuRenderer, PresentationSchedule, Scheduler, Session, SessionOptions,
};

fn main() -> terminal_engine::Result<()> {
    let mut gpu = NativeGpuRenderer::new("monospace", 14.0)?;
    println!("{}", gpu.graphics_info()?);
    let metrics = gpu.metrics();
    let columns = 48;
    let rows = 6;
    let mut session = Session::replay({
        let mut options: SessionOptions = SessionOptions::default();
        options.columns = columns;
        options.rows = rows;
        options.cell_width = metrics.width;
        options.cell_height = metrics.height;
        options.shell_integration = false;
        options
    })?;
    session.feed(b"\x1b[?25l\x1b[44;97mPublic terminal engine GPU consumer\x1b[0m\r\nHeadless EGL: render -> texture -> readback")?;
    let mut scheduler = Scheduler::default();
    let id = scheduler.insert(session)?;
    let mut presentation = PresentationSchedule::new(id);
    scheduler.service();

    // The consumer uses its own shared EGL context and an offscreen framebuffer.
    let mut host = gpu.create_host()?;
    scheduler.present_gpu(&mut presentation, &mut gpu, |frame| {
        let mut frame = frame.ok_or("missing first GPU frame")?;
        assert_ne!(frame.info().texture, 0);
        host.present(&mut frame)?;
        frame.release()?;
        Ok(())
    })?;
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
    // Measure one idle window, then the next output-to-texture turn. No periodic timer.
    let before = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    let start = Instant::now();
    let woke = scheduler.wait_for_presentation(&presentation, Some(Duration::from_millis(100)))?;
    let elapsed = start.elapsed();
    let after = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    let cpu = Duration::try_from(after - before).unwrap();
    assert!(!woke, "idle presentation rescheduled itself");
    let start = Instant::now();
    scheduler
        .with_session(id, |session| session.feed(b"\r\nnew output"))
        .unwrap()
        .1?;
    scheduler.service();
    assert!(scheduler.presentation_ready(&presentation, Instant::now())?);
    scheduler.present_gpu(&mut presentation, &mut gpu, |frame| {
        let mut frame = frame.ok_or("missing updated GPU frame")?;
        host.present(&mut frame)?;
        frame.release()?;
        Ok(())
    })?;
    println!(
        "idle={elapsed:?} owner_cpu={cpu:?} idle_wakes=0 update_to_present={:?}",
        start.elapsed()
    );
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
