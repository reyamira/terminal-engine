//! Real Linux GPU handoff: shared EGL texture versus linear DMA-BUF export/import.
//!
//! Run with DISPLAY and WAYLAND_DISPLAY unset. Arguments: render-node columns rows iterations.
//! Both consumers execute a GPU framebuffer blit. Readbacks only verify pixels, outside timing.
//! DMA-BUF timing includes producer completion and consumer glFinish: this synchronous example
//! retains the storage lease until consumption completes, not a production async compositor.
#[path = "render_interop/egl_consumer.rs"]
mod egl_consumer;

use std::{os::fd::AsRawFd, time::Instant};
use terminal_engine::{
    EglDevice, GpuDmabufPool, GpuPendingDmabuf, NativeGpuRenderer, Session, SessionOptions,
};

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

fn wait_ready(pending: &mut GpuPendingDmabuf) -> Result<terminal_engine::GpuDmabufLease> {
    // poll is the completion event, not a timed retry loop. Five seconds bounds GPU hangs.
    let mut fd = libc::pollfd {
        fd: pending.completion_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let result = unsafe { libc::poll(&mut fd, 1, 5_000) };
    if result != 1 || fd.revents & libc::POLLIN == 0 {
        return Err(format!(
            "producer fence wait failed: result={result} events={:#x}",
            fd.revents
        )
        .into());
    }
    pending
        .try_complete()?
        .ok_or_else(|| "signalled producer fence is not ready".into())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let node = args.next().unwrap_or_else(|| "/dev/dri/renderD128".into());
    let columns: u32 = args.next().map_or(Ok(80), |v| v.parse())?;
    let rows: u32 = args.next().map_or(Ok(24), |v| v.parse())?;
    let iterations: u32 = args.next().map_or(Ok(32), |v| v.parse())?;
    if columns == 0 || rows == 0 || iterations == 0 || args.next().is_some() {
        return Err("usage: render_interop [render-node [columns rows iterations]]; dimensions and iterations must be positive".into());
    }
    let mut producer_device = EglDevice::new(&node)?;
    // The owned EGL host outlives every renderer and its shared consumers.
    let mut gpu =
        unsafe { NativeGpuRenderer::from_egl("monospace", 14.0, producer_device.handles())? };
    println!("graphics={} node={node}", gpu.graphics_info()?);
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
    // Distinct top/bottom and RGB regions expose inversion, channel-order and pitch errors.
    session.feed(b"\x1b[?25l\x1b[44;97mNative EGL / DMA-BUF pixel equivalence\x1b[0m\r\n\x1b[41m RED \x1b[42m GREEN \x1b[44m BLUE \x1b[0m\r\nUnicode: \xe2\x94\x8c\xe2\x94\x80\xe2\x94\x90 \xce\xbb \xe4\xb8\xad\r\n")?;
    session.feed(
        format!("\x1b[{rows};1H\x1b[45;93mBOTTOM: top-left linear BGRA, pitch checked\x1b[0m")
            .as_bytes(),
    )?;
    let mut direct = gpu.create_host()?;
    let mut pool = GpuDmabufPool::new(&gpu, &node, 1, u64::MAX)?;
    // This context has no EGL share relation to the producer: only the FD crosses.
    let mut imported = egl_consumer::Consumer::new(&node)?;
    {
        let mut frame = session
            .render_gpu(&mut gpu)?
            .ok_or("missing initial GPU frame")?;
        direct.present(&mut frame)?;
        frame.release()?;
    }
    let reference = direct.readback()?.data.to_vec();
    let mut first = gpu.lease_latest()?.ok_or("missing retained texture")?;
    let mut pending = first
        .export_pooled_dmabuf(&mut pool)?
        .ok_or("new export pool is full")?;
    first.release()?;
    let lease = wait_ready(&mut pending)?;
    let import_start = Instant::now();
    imported.import(&lease)?;
    let import_us = import_start.elapsed().as_secs_f64() * 1e6;
    imported.present()?;
    imported.finish()?;
    let pixels = imported.readback()?;
    let stride = lease.width as usize * 4;
    let mut mismatches = 0usize;
    let mut max_difference = 0u8;
    for (actual, expected) in pixels
        .chunks_exact(stride)
        .zip(reference.rchunks_exact(stride))
    {
        for (&a, &b) in actual.iter().zip(expected) {
            mismatches += usize::from(a != b);
            max_difference = max_difference.max(a.abs_diff(b));
        }
    }
    if pixels.len() != reference.len() || mismatches != 0 {
        return Err(format!("GPU pixels differ: bytes={} expected={} mismatched_channels={mismatches} max_channel_difference={max_difference}", pixels.len(), reference.len()).into());
    }
    println!(
        "pixels={}x{} equal=true mismatched_channels={mismatches} max_channel_difference={max_difference} fourcc={:#x} modifier={:#x} stride={} offset={} import_setup_us={import_us:.3}",
        lease.width, lease.height, lease.fourcc, lease.modifier, lease.stride, lease.offset
    );
    // One slot always refers to this allocation; retain the EGLImage cache while the pool lives.
    drop(lease);

    let mut direct_submit = 0.0;
    let mut export_submit = 0.0;
    let mut export_ready = 0.0;
    let mut import_submit = 0.0;
    let mut import_complete = 0.0;
    for _ in 0..iterations {
        let mut frame = gpu.lease_latest()?.ok_or("missing direct frame")?;
        let start = Instant::now();
        direct.present(&mut frame)?;
        frame.release()?;
        direct_submit += start.elapsed().as_secs_f64();

        let mut frame = gpu.lease_latest()?.ok_or("missing export frame")?;
        let start = Instant::now();
        let mut pending = frame
            .export_pooled_dmabuf(&mut pool)?
            .ok_or("released export slot is unavailable")?;
        frame.release()?;
        export_submit += start.elapsed().as_secs_f64();
        let start = Instant::now();
        let lease = wait_ready(&mut pending)?;
        export_ready += start.elapsed().as_secs_f64();
        let start = Instant::now();
        imported.present()?;
        import_submit += start.elapsed().as_secs_f64();
        let start = Instant::now();
        imported.finish()?;
        import_complete += start.elapsed().as_secs_f64();
        drop(lease);
    }
    let per_frame = 1e6 / f64::from(iterations);
    println!(
        "workload={columns}x{rows} iterations={iterations} timings=mean_cpu_wall_us no_render=true diagnostic_readbacks_excluded=true"
    );
    println!(
        "direct_submit_us={:.3} export_submit_us={:.3} producer_fence_wait_us={:.3} cached_import_blit_submit_us={:.3} imported_consumer_finish_us={:.3}",
        direct_submit * per_frame,
        export_submit * per_frame,
        export_ready * per_frame,
        import_submit * per_frame,
        import_complete * per_frame
    );
    println!(
        "export_pool={:?} producer={:?} direct_presentations={} direct_diagnostic_readbacks={}",
        pool.stats(),
        gpu.stats()?,
        direct.presentations(),
        direct.diagnostic_readbacks()
    );
    imported.close()?;
    pool.close()?;
    direct.close()?;
    gpu.close()?;
    producer_device.close()?;
    Ok(())
}
