use super::{
    Args, Deadline, Result, colored, diagnostic::Snapshot, resources, sample::Sample, session,
};
use std::os::fd::AsRawFd;
use terminal_engine::{
    dmabuf::{native::ExportPool, sync_file::SyncFile},
    wgpu_renderer::{GpuResources, RenderOptions, wgpu},
};

fn reclaim(pool: &mut ExportPool, deadline: &Deadline) -> Result<()> {
    loop {
        pool.reclaim()?;
        if pool.stats()?.pending == 0 {
            return Ok(());
        }
        // Rebuild after each completion: poll wakes for ANY fence, not ALL.
        // Keeping stale signalled FDs would spin and could hide the deadline.
        let descriptors = pool.completion_fds()?;
        if descriptors.is_empty() {
            return Err("pending pool has no completion fence".into());
        }
        let mut fds: Vec<_> = descriptors
            .iter()
            .map(|fd| libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let remaining = deadline.remaining()?;
        let timeout = remaining.as_millis().max(1).min(i32::MAX as u128) as i32;
        // SAFETY: fds owns a valid pollfd array; descriptors keep its FDs alive.
        let status = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if status < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.into());
        }
        if status == 0 {
            return Err("consumer release fence deadline expired".into());
        }
        if fds
            .iter()
            .any(|fd| fd.revents & (libc::POLLERR | libc::POLLNVAL) != 0)
        {
            return Err("consumer release fence poll failed".into());
        }
    }
}

pub(super) fn batch(
    args: &Args,
    producer: &wgpu::Device,
    producer_queue: &wgpu::Queue,
    consumer: &wgpu::Device,
    consumer_queue: &wgpu::Queue,
    shared: &GpuResources,
    options: &RenderOptions,
    batch: usize,
    deadline: &Deadline,
    report: &mut resources::Report<'_>,
) -> Result<()> {
    let (columns, rows) = if batch % 2 == 0 { (40, 8) } else { (80, 24) };
    let (width, height) = options.dimensions(columns, rows)?;
    let mut source = session((options.cell_width, options.cell_height))?;
    source.resize(columns, rows, options.cell_width, options.cell_height)?;
    let mut renderer = shared.renderer(options.clone())?;
    let present = producer.create_texture(&wgpu::TextureDescriptor {
        label: Some("stability BGRA export source"),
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
    // SAFETY: This owner thread serializes all submissions and leases. Every
    // source matches the producer device, dimensions, format, and copy usage.
    let mut pool = unsafe { ExportPool::new(producer, producer_queue, width, height, args.slots) }?;
    let compositor = Sample::new(consumer, width, height);
    let mut previous = Vec::new();
    let mut pending_observed = 0;
    for wave in 0..args.export_batches {
        deadline.remaining()?;
        let mut exports = Vec::with_capacity(args.slots);
        let mut references = Vec::with_capacity(args.slots);
        for slot in 0..args.slots {
            let revision = (wave * args.slots + slot) as u64;
            source.feed(format!("\x1b[?25l\x1b[4{};97m\x1b[2J\x1b[HEXPORT {batch:08}/{revision:08} λ 中\x1b[0m\x1b[2;1H\x1b[41m RED \x1b[42m GREEN \x1b[44m BLUE \x1b[0m", revision % 2 + 1).as_bytes())?;
            renderer.render(&mut source)?;
            let mut encoder = producer.create_command_encoder(&Default::default());
            renderer.encode_present(&mut encoder, &present)?;
            producer_queue.submit([encoder.finish()]);
            // No producer-side CPU wait: publication exports an acquire fence.
            exports.push(
                unsafe { pool.try_publish(&present, revision) }?
                    .ok_or("free export slot missing")?,
            );
            references.push(Snapshot::enqueue(
                producer,
                producer_queue,
                renderer.native_texture(),
            ));
        }
        if unsafe { pool.try_publish(&present, u64::MAX) }?.is_some() {
            return Err("leased export pool did not apply backpressure".into());
        }
        let mut actuals = Vec::with_capacity(args.slots);
        let mut held = Vec::with_capacity(args.slots);
        let mut fences = Vec::with_capacity(args.slots);
        for lease in exports {
            let descriptor = lease.descriptor()?;
            if let Some(fd) = descriptor.acquire.into_owned_fd() {
                SyncFile::from_owned_fd(fd)?;
            }
            // SAFETY: Both devices use the selected DRM node. acquire installs
            // the producer sync_file wait on the independent consumer queue.
            let imported = unsafe { lease.acquire(consumer, consumer_queue) }?;
            compositor.submit(consumer, consumer_queue, imported.texture());
            actuals.push(Snapshot::enqueue(
                consumer,
                consumer_queue,
                compositor.target(),
            ));
            held.push(imported);
        }
        fences.push(held.pop().ok_or("missing consumer import")?.release()?);
        if pool.stats()?.pending != 1 {
            return Err("released export was not retained pending completion".into());
        }
        pool.reclaim()?;
        if !fences[0].is_signalled()? {
            pending_observed += 1;
            if pool.stats()?.pending != 1 || pool.stats()?.available != 0 {
                return Err("unsignalled consumer storage became reusable".into());
            }
            // Do not publish here: the fence may signal after this observation.
            // try_publish would then correctly reclaim it before reserving a slot.
        }
        for imported in held {
            fences.push(imported.release()?);
        }
        // Wait on consumer completion sync_files, not a timer or a per-frame
        // device idle. One bounded wait phase handles the whole diagnostic wave.
        reclaim(&mut pool, deadline)?;
        if pool.stats()?.available != args.slots {
            return Err("export pool failed to recover capacity".into());
        }
        deadline.finish(consumer)?;
        deadline.finish(producer)?;
        for (reference, actual) in references.into_iter().zip(actuals) {
            let mut expected = reference.pixels()?;
            for pixel in expected.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            let actual = actual.pixels()?;
            if actual != expected {
                return Err("independent Vulkan sampling changed exported pixels".into());
            }
            colored(&actual)?;
            if actual == previous {
                return Err("export revision did not change pixels".into());
            }
            previous = actual;
        }
        drop(fences);
    }
    let stats = pool.stats()?;
    if stats.completed != (args.export_batches * args.slots) as u64
        || stats.reuses < args.slots as u64
    {
        return Err(format!("export completion/reuse accounting failed: {stats:?}").into());
    }
    // Abandonment is not recovery: uncertain consumer ownership quarantines a
    // slot. A separate pool makes that contract independent of healthy reuse.
    let mut abandoned = unsafe { ExportPool::new(producer, producer_queue, width, height, 1) }?;
    drop(unsafe { abandoned.try_publish(&present, u64::MAX) }?.ok_or("missing abandonment slot")?);
    if abandoned.stats()?.quarantined != 1
        || unsafe { abandoned.try_publish(&present, u64::MAX) }?.is_some()
    {
        return Err("abandoned export storage was reused".into());
    }
    deadline.finish(producer)?;
    deadline.finish(consumer)?;
    report.stage(
        Some(batch),
        "export_retained",
        resources::Snapshot::capture(&args.node)?,
    )?;
    println!(
        "export batch={batch} completed={} reuses={} pending_observed={pending_observed} backpressure=true sampled_pixels_equal=true fences=sync_file independent_devices=true",
        stats.completed, stats.reuses
    );
    Ok(())
}
