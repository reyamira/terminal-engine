//! Real Ghostty EGL -> linear DMA-BUF -> WGPU Vulkan sampled composition.
//! No normal WGPU texture export is implemented or implied by this probe.
//! Arguments: render-node columns rows iterations. All dimensions are terminal cells.
mod sample;
use terminal_engine::dmabuf::vulkan;

use std::{
    os::fd::AsRawFd,
    path::Path,
    time::{Duration, Instant},
};
use terminal_engine::{
    EglDevice, GpuDmabufLease, GpuDmabufPool, GpuPendingDmabuf, NativeGpuRenderer, Session,
    SessionOptions, wgpu_renderer::Readback,
};

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

fn ready(pending: &mut GpuPendingDmabuf) -> Result<GpuDmabufLease> {
    let mut fd = libc::pollfd {
        fd: pending.completion_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // This blocking event wait is a bounded probe, not a compositor scheduling model.
    let result = unsafe { libc::poll(&mut fd, 1, 5_000) };
    if result != 1 || fd.revents & libc::POLLIN == 0 {
        return Err(format!(
            "producer completion failed: result={result} events={:#x}",
            fd.revents
        )
        .into());
    }
    pending
        .try_complete()?
        .ok_or_else(|| "signalled producer did not complete".into())
}
fn equivalent(reference: &[u8], actual: &[u8], width: u32, height: u32) -> Result<()> {
    let row_bytes = width as usize * 4;
    if reference.len() != row_bytes * height as usize || reference.len() != actual.len() {
        return Err("consumer pixel dimensions differ".into());
    }
    let mut mismatches = 0;
    let mut max_difference = 0;
    // Native source readback is bottom-left RGBA. The imported AR24 texture is top-left BGRA.
    for (source, output) in reference
        .rchunks_exact(row_bytes)
        .zip(actual.chunks_exact(row_bytes))
    {
        for (rgba, bgra) in source.chunks_exact(4).zip(output.chunks_exact(4)) {
            for (a, b) in [rgba[2], rgba[1], rgba[0], rgba[3]]
                .into_iter()
                .zip(bgra.iter().copied())
            {
                mismatches += usize::from(a != b);
                max_difference = max_difference.max(a.abs_diff(b));
            }
        }
    }
    if mismatches != 0 {
        return Err(format!("sampled GPU output differs: mismatched_channels={mismatches} max_channel_difference={max_difference}").into());
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let node = args.next().unwrap_or_else(|| "/dev/dri/renderD128".into());
    let columns: u32 = args.next().map_or(Ok(80), |v| v.parse())?;
    let rows: u32 = args.next().map_or(Ok(24), |v| v.parse())?;
    let iterations: u32 = args.next().map_or(Ok(8), |v| v.parse())?;
    if columns == 0 || rows == 0 || iterations < 2 || args.next().is_some() {
        return Err("usage: vulkan_ghostty [render-node [columns rows iterations]]; dimensions positive, iterations >= 2".into());
    }
    let (device, queue) = pollster::block_on(vulkan::device(Path::new(&node)))?;
    let mut owner = EglDevice::new(&node)?;
    // Both producer and Vulkan consumer selected the same exact Linux DRM device.
    let mut gpu = unsafe { NativeGpuRenderer::from_egl("monospace", 14.0, owner.handles())? };
    println!("producer_graphics={}", gpu.graphics_info()?);
    let metrics = gpu.metrics();
    let mut session = Session::replay({
        let mut options: SessionOptions = SessionOptions::default();
        options.columns = columns;
        options.rows = rows;
        options.cell_width = metrics.width;
        options.cell_height = metrics.height;
        options.shell_integration = false;
        options
    })?;
    session.feed(b"\x1b[?25l\x1b[44;97mGPU export/import composition\x1b[0m\r\n\x1b[41m RED \x1b[42m GREEN \x1b[44m BLUE \x1b[0m\r\nUnicode: \xce\xbb \xe4\xb8\xad\r\n")?;
    let mut pool = GpuDmabufPool::new(&gpu, &node, 1, u64::MAX)?;
    let sample = sample::Sample::new(&device, columns * metrics.width, rows * metrics.height);
    let mut readback = Readback::new(&device, columns * metrics.width, rows * metrics.height)?;
    let mut totals = [0.0; 7];
    let mut previous = Vec::new();
    for revision in 0..iterations {
        session.feed(
            format!(
                "\x1b[{rows};1H\x1b[4{};93mREVISED GPU FRAME {revision:08}\x1b[0m",
                revision % 2 + 1
            )
            .as_bytes(),
        )?;
        let mut frame = session
            .render_gpu(&mut gpu)?
            .ok_or("changed terminal produced no frame")?;
        let start = Instant::now();
        let mut pending = frame
            .export_pooled_dmabuf(&mut pool)?
            .ok_or("released export slot unavailable")?;
        frame.release()?;
        totals[0] += start.elapsed().as_secs_f64();
        let start = Instant::now();
        let lease = ready(&mut pending)?;
        totals[1] += start.elapsed().as_secs_f64();
        let start = Instant::now();
        let (texture, external_features) = unsafe {
            vulkan::import_fd(
                &device,
                lease.fd(),
                lease.width,
                lease.height,
                lease.stride,
                lease.offset,
                lease.fourcc,
                lease.modifier,
            )
        }?;
        totals[2] += start.elapsed().as_secs_f64();
        if revision == 0 {
            println!(
                "driver_external_format_features={external_features:?} ordinary_wgpu_texture_export=false"
            );
        }
        let start = Instant::now();
        unsafe { vulkan::ownership(&device, &queue, &texture, true) }?;
        totals[3] += start.elapsed().as_secs_f64();
        let start = Instant::now();
        sample.submit(&device, &queue, &texture);
        totals[4] += start.elapsed().as_secs_f64();
        let start = Instant::now();
        let mut actual = readback.read(&device, &queue, sample.target())?;
        for rgba in actual.chunks_exact_mut(4) {
            rgba.swap(0, 2);
        }
        totals[5] += start.elapsed().as_secs_f64();
        equivalent(gpu.readback()?.data, &actual, lease.width, lease.height)?;
        if revision > 0 && previous == actual {
            return Err("new revision did not change imported pixels".into());
        }
        previous = actual;
        let start = Instant::now();
        let release = unsafe { vulkan::ownership(&device, &queue, &texture, false) }?;
        device.poll(wgpu::PollType::Wait {
            submission_index: release,
            timeout: Some(Duration::from_secs(5)),
        })?;
        totals[6] += start.elapsed().as_secs_f64();
        // The imported texture and storage lease outlive the consumer's external ownership release.
        drop(texture);
        drop(lease);
    }
    let factor = 1e6 / f64::from(iterations);
    println!(
        "pixels={}x{} revisions={iterations} equivalent=true mismatched_channels=0 changed_each_revision=true",
        columns * metrics.width,
        rows * metrics.height
    );
    println!(
        "timings=mean_cpu_wall_us rendering_excluded=true diagnostics_separate=true import_cache=false"
    );
    for (name, value) in [
        "export_submit",
        "producer_fence_wait",
        "vulkan_import_setup",
        "ownership_acquire_submit",
        "compositor_sample_submit",
        "diagnostic_readback",
        "ownership_release_and_wait",
    ]
    .into_iter()
    .zip(totals)
    {
        println!("{name}_us={:.3}", value * factor);
    }
    println!("export_pool={:?} producer={:?}", pool.stats(), gpu.stats()?);
    pool.close()?;
    gpu.close()?;
    owner.close()?;
    Ok(())
}
