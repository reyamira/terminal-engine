//! Production glyphon -> asynchronous pooled Vulkan DMA-BUF -> independent device.
mod diagnostic;
mod sample;

use diagnostic::Snapshot;
use std::{
    os::fd::{AsRawFd, OwnedFd},
    path::Path,
    time::{Duration, Instant},
};
use terminal_engine::dmabuf::{native::ExportPool, sync_file::SyncFile, vulkan};
use terminal_engine::{
    Session, SessionOptions,
    wgpu_renderer::{GpuResources, RenderOptions},
};

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

fn finish_diagnostics(device: &wgpu::Device) -> Result<()> {
    device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: Some(Duration::from_secs(5)),
    })?;
    Ok(())
}
fn fd_count() -> Result<usize> {
    Ok(std::fs::read_dir("/proc/self/fd")?.count())
}
fn wait_releases(pool: &mut ExportPool) -> Result<()> {
    // Event-driven, bounded batch diagnostic wait. The export API itself never waits.
    let descriptors = pool.completion_fds()?;
    let mut fds: Vec<_> = descriptors
        .iter()
        .map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    if !fds.is_empty() {
        let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 5_000) };
        if result < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if result == 0 {
            return Err("consumer batch completion timed out".into());
        }
    }
    pool.reclaim()?;
    if pool.stats()?.pending != 0 {
        return Err("consumer completion did not reclaim every slot".into());
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let node = args.next().unwrap_or_else(|| "/dev/dri/renderD128".into());
    let columns: u32 = args.next().map_or(Ok(40), |v| v.parse())?;
    let rows: u32 = args.next().map_or(Ok(8), |v| v.parse())?;
    let iterations: u32 = args.next().map_or(Ok(6), |v| v.parse())?;
    if columns == 0 || rows == 0 || iterations < 4 || args.next().is_some() {
        return Err("usage: vulkan_export [render-node [columns rows iterations]]; positive dimensions, iterations >= 4".into());
    }
    let (producer, producer_queue) =
        pollster::block_on(vulkan::explicit_sync_device(Path::new(&node)))?;
    let (consumer, consumer_queue) =
        pollster::block_on(vulkan::explicit_sync_device(Path::new(&node)))?;
    let options = RenderOptions::default();
    let (width, height) = options.dimensions(columns, rows)?;
    let mut session = Session::replay({
        let mut configured: SessionOptions = Default::default();
        configured.columns = columns;
        configured.rows = rows;
        configured.cell_width = options.cell_width;
        configured.cell_height = options.cell_height;
        configured.shell_integration = false;
        configured
    })?;
    session.feed(b"\x1b[?25l\x1b[44;97mGLYPHON DMA-BUF EXPORT\x1b[0m\r\n\x1b[41m RED \x1b[42m GREEN \x1b[44m BLUE \x1b[0m\r\nUnicode: \xce\xbb \xe4\xb8\xad\r\n")?;
    let resources = GpuResources::new(&producer, &producer_queue);
    let mut renderer = resources.renderer(options)?;
    let present = producer.create_texture(&wgpu::TextureDescriptor {
        label: Some("glyphon BGRA export source"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    const SLOTS: usize = 3;
    // All submissions are serialized on this thread and all textures match devices.
    let mut pool = unsafe { ExportPool::new(&producer, &producer_queue, width, height, SLOTS) }?;
    if unsafe { ExportPool::new(&producer, &producer_queue, width, height, 0) }.is_ok()
        || unsafe { pool.try_publish(renderer.native_texture(), 0) }.is_ok()
    {
        return Err("invalid pool/source was accepted".into());
    }
    let non_sync: OwnedFd = std::fs::File::open("/dev/null")?.into();
    if SyncFile::from_owned_fd(non_sync).is_ok() {
        return Err("non-sync-file FD was accepted".into());
    }
    let compositor = sample::Sample::new(&consumer, width, height);
    let mut previous = Vec::new();
    let mut baseline_fds = None;
    let mut fd_delta = 0isize;
    let mut batches = 0;
    let mut pending_observed = 0;
    let start = Instant::now();
    for first in (0..iterations).step_by(SLOTS) {
        let count = SLOTS.min((iterations - first) as usize);
        let mut exports = Vec::with_capacity(count);
        let mut references = Vec::with_capacity(count);
        // Fill the pool before permitting any consumer release.
        for revision in first..first + count as u32 {
            session.feed(
                format!(
                    "\x1b[{rows};1H\x1b[4{};93mREVISION {revision:08}\x1b[0m",
                    revision % 2 + 1
                )
                .as_bytes(),
            )?;
            renderer.render(&mut session)?;
            let mut encoder = producer.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("glyphon BGRA presentation"),
            });
            renderer.encode_present(&mut encoder, &present)?;
            producer_queue.submit([encoder.finish()]);
            exports.push(
                unsafe { pool.try_publish(&present, u64::from(revision)) }?
                    .ok_or("free export slot missing")?,
            );
            references.push(Snapshot::enqueue(
                &producer,
                &producer_queue,
                renderer.native_texture(),
            ));
        }
        if count == SLOTS && unsafe { pool.try_publish(&present, u64::MAX) }?.is_some() {
            return Err("leased pool did not apply backpressure".into());
        }
        let mut actuals = Vec::with_capacity(count);
        let mut release_fences = Vec::with_capacity(count);
        let mut held = Vec::with_capacity(count);
        for lease in exports {
            let descriptor = lease.descriptor()?;
            if let Some(fd) = descriptor.acquire.into_owned_fd() {
                SyncFile::from_owned_fd(fd)?;
            }
            let imported = unsafe { lease.acquire(&consumer, &consumer_queue) }?;
            compositor.submit(&consumer, &consumer_queue, imported.texture());
            actuals.push(Snapshot::enqueue(
                &consumer,
                &consumer_queue,
                compositor.target(),
            ));
            held.push(imported);
        }
        // Keep the other slots leased while checking the final consumer fence.
        // Fence readiness can change at any time; inspect it after reclamation.
        release_fences.push(held.pop().ok_or("missing final import")?.release()?);
        if pool.stats()?.pending != 1 {
            return Err("released slot was not retained pending completion".into());
        }
        pool.reclaim()?;
        if !release_fences[0].is_signalled()? {
            pending_observed += 1;
            if pool.stats()?.pending != 1 {
                return Err("unsignalled consumer storage was reused early".into());
            }
        }
        for imported in held {
            release_fences.push(imported.release()?);
        }
        // One completion wait per diagnostic batch/device, never one per exported frame.
        finish_diagnostics(&consumer)?;
        finish_diagnostics(&producer)?;
        wait_releases(&mut pool)?;
        if pool.stats()?.available != SLOTS {
            return Err("completed slots are not reusable".into());
        }
        for (reference, actual) in references.into_iter().zip(actuals) {
            let mut reference = reference.pixels()?;
            for rgba in reference.chunks_exact_mut(4) {
                rgba.swap(0, 2);
            }
            let actual = actual.pixels()?;
            if actual != reference {
                let mismatches = actual
                    .iter()
                    .zip(&reference)
                    .filter(|(a, b)| a != b)
                    .count();
                return Err(format!("native export pixel mismatch: channels={mismatches}").into());
            }
            if actual == previous {
                return Err("exported revision did not change pixels".into());
            }
            if !actual
                .chunks_exact(4)
                .any(|pixel| pixel[0] != pixel[1] || pixel[1] != pixel[2])
            {
                return Err("glyphon output has no colored pixels".into());
            }
            previous = actual;
        }
        drop(release_fences);
        let fds = fd_count()?;
        if let Some(baseline) = baseline_fds {
            fd_delta = fds as isize - baseline as isize;
            if fd_delta > 0 {
                return Err(format!("FD count grew after warmed batch: delta={fd_delta}").into());
            }
        } else {
            baseline_fds = Some(fds);
        }
        batches += 1;
    }
    // An abandoned lease cannot silently permit storage reuse.
    let mut cancelled = unsafe { ExportPool::new(&producer, &producer_queue, width, height, 1) }?;
    drop(unsafe { cancelled.try_publish(&present, u64::MAX) }?.ok_or("missing cancellation slot")?);
    if cancelled.stats()?.quarantined != 1
        || unsafe { cancelled.try_publish(&present, u64::MAX) }?.is_some()
    {
        return Err("abandoned lease allowed storage reuse".into());
    }
    finish_diagnostics(&producer)?;
    let stats = pool.stats()?;
    if stats.completed != u64::from(iterations) || stats.reuses == 0 {
        return Err("completion/reuse accounting failed".into());
    }
    println!(
        "native_export pixels={width}x{height} revisions={iterations} equivalent=true mismatched_channels=0 changed_each_revision=true"
    );
    println!(
        "export_pool={stats:?} max_in_flight={SLOTS} diagnostic_batches={batches} exhaustion=true pending_release_observed={pending_observed} cancelled_quarantined=true invalid_inputs_rejected=true fd_delta_after_warmup={fd_delta}"
    );
    println!(
        "sync=sync_file_gpu_waits producer_and_consumer=true per_frame_cpu_wait=false implicit_sync_assumed=false independent_logical_device=true"
    );
    println!(
        "path=glyphon_rgba_to_bgra_then_gpu_copy_to_linear_dmabuf ordinary_wgpu_texture_export=false elapsed_ms={:.3} diagnostics_included=true",
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}
