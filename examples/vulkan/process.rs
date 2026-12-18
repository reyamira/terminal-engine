//! Real producer/child-compositor probe; diagnostics are outside the transport.
mod diagnostic;
mod sample;
mod process_export {
    pub mod child;
    pub mod ipc;
}
use diagnostic::Snapshot;
use process_export::ipc::{LIMIT, Running, finish, limits, read_u64, write_u64};
use std::{io::Write, os::fd::AsFd, path::Path, time::Instant};
use terminal_engine::dmabuf::{
    native::{ConsumerFrame, ExportPool},
    transport::{Channel, Consumer, Producer},
    vulkan,
};
use terminal_engine::{
    Session, SessionOptions,
    wgpu_renderer::{GpuResources, RenderOptions},
};

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let first = args.next().unwrap_or_else(|| "/dev/dri/renderD128".into());
    if first.starts_with("--") {
        return process_export::child::run(&first, args.collect());
    }
    let node = first;
    let columns: u32 = args.next().map_or(Ok(80), |v| v.parse())?;
    let rows: u32 = args.next().map_or(Ok(24), |v| v.parse())?;
    let iterations: u32 = args.next().map_or(Ok(6), |v| v.parse())?;
    if columns == 0 || rows == 0 || iterations < 6 || args.next().is_some() {
        return Err(
            "usage: vulkan_process [render-node [columns rows iterations]]; iterations >= 6".into(),
        );
    }
    let start = Instant::now();
    let (device, queue) = pollster::block_on(vulkan::explicit_sync_device(Path::new(&node)))?;
    let options = RenderOptions::default();
    let (width, height) = options.dimensions(columns, rows)?;
    let uuid = vulkan::device_uuid(&device)?;
    let mut scene = Scene::new(&device, &queue, options, columns, rows, width, height)?;
    let mut pool = unsafe { ExportPool::new(&device, &queue, width, height, 3) }?;
    let (parent, child) = Channel::pair(uuid, limits(width, height), LIMIT)?;
    let (mut process, mut control) =
        Running::spawn("--consumer", &node, width, height, iterations, child)?;
    let mut transport = Producer::new(parent);
    let mut baseline = None;
    let mut fd_delta = 0isize;
    let mut previous = Vec::new();
    for first in (0..iterations).step_by(3) {
        let count = 3.min(iterations - first);
        write_u64(&mut control, u64::from(count))?;
        let mut expected = Vec::new();
        for revision in first..first + count {
            scene.render(&device, &queue, revision, rows)?;
            let lease = unsafe { pool.try_publish(&scene.present, u64::from(revision)) }?
                .ok_or("missing free slot")?;
            unsafe { transport.send(lease) }?;
            expected.push(Snapshot::enqueue(
                &device,
                &queue,
                scene.renderer.native_texture(),
            ));
        }
        if count == 3 && unsafe { pool.try_publish(&scene.present, u64::MAX) }?.is_some() {
            return Err("slot exhaustion failed".into());
        }
        finish(&device)?;
        for snapshot in expected {
            let mut bytes = snapshot.pixels()?;
            for pixel in bytes.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            if bytes == previous {
                return Err("revision pixels did not change".into());
            }
            control.write_all(&bytes)?;
            previous = bytes;
        }
        if read_u64(&mut control)? != u64::from(count) {
            return Err("child pixel comparison failed".into());
        }
        for _ in 0..count {
            transport.receive_release()?;
        }
        finish(&device)?;
        for fd in pool.completion_fds()? {
            terminal_engine::dmabuf::transport::wait_readable(fd.as_fd(), LIMIT)?;
        }
        pool.reclaim()?;
        if pool.stats()?.available != 3 || transport.pending() != 0 {
            return Err("release/reuse failed".into());
        }
        if read_u64(&mut control)? != 0 {
            return Err("child FD leak".into());
        }
        let fds = ipc_fd_count()?;
        if let Some(baseline) = baseline {
            fd_delta = fds as isize - baseline;
            if fd_delta > 0 {
                return Err(format!("producer FD leak: {fd_delta}").into());
            }
        } else {
            baseline = Some(fds as isize);
        }
    }
    write_u64(&mut control, 0)?;
    process.finish()?;
    let stats = pool.stats()?;
    if stats.completed != u64::from(iterations) || stats.reuses == 0 {
        return Err("revision completion/reuse accounting failed".into());
    }
    drop(transport);
    drop(control);
    // Consumer exits while holding an imported frame, without any release packet.
    let before_abandon = ipc_fd_count()?;
    for _ in 0..2 {
        let mut abandoned = unsafe { ExportPool::new(&device, &queue, width, height, 1) }?;
        let (parent, child) = Channel::pair(uuid, limits(width, height), LIMIT)?;
        let (mut process, mut control) =
            Running::spawn("--abandon", &node, width, height, 1, child)?;
        let mut transport = Producer::new(parent);
        let lease = unsafe { abandoned.try_publish(&scene.present, 1000) }?
            .ok_or("missing abandonment slot")?;
        unsafe { transport.send(lease) }?;
        if read_u64(&mut control)? != 1 {
            return Err("consumer did not hold import".into());
        }
        process.finish()?;
        if transport.receive_release().is_ok() {
            return Err("dead consumer fabricated release".into());
        }
        drop(transport);
        if abandoned.stats()?.quarantined != 1
            || unsafe { abandoned.try_publish(&scene.present, 1001) }?.is_some()
        {
            return Err("abandonment reused live storage".into());
        }
        finish(&device)?;
    }
    if ipc_fd_count()? > before_abandon {
        return Err("consumer-exit FD leak".into());
    }
    // The independent producer process exits while this consumer retains its import.
    let (consumer_device, consumer_queue) =
        pollster::block_on(vulkan::explicit_sync_device(Path::new(&node)))?;
    let compositor = sample::Sample::new(&consumer_device, width, height);
    let mut orphan_baseline = None;
    for _ in 0..3 {
        let (parent, child) = Channel::pair(uuid, limits(width, height), LIMIT)?;
        let (mut process, mut control) =
            Running::spawn("--producer-exit", &node, width, height, 1, child)?;
        let mut consumer = Consumer::new(parent);
        let descriptor = consumer.receive()?;
        let imported =
            unsafe { ConsumerFrame::acquire(descriptor, &consumer_device, &consumer_queue) }?;
        write_u64(&mut control, 1)?;
        process.finish()?;
        // Sample only after the producer's process and its Vulkan allocation are gone.
        compositor.submit(&consumer_device, &consumer_queue, imported.texture());
        let actual = Snapshot::enqueue(&consumer_device, &consumer_queue, compositor.target());
        finish(&consumer_device)?;
        let bytes = actual.pixels()?;
        if bytes
            .chunks_exact(4)
            .any(|pixel| pixel != [17, 53, 211, 255])
        {
            return Err("producer-exit pixel mismatch".into());
        }
        drop(imported);
        drop(consumer);
        drop(control);
        let fds = ipc_fd_count()?;
        if let Some(baseline) = orphan_baseline {
            if fds > baseline {
                return Err("producer-exit FD leak".into());
            }
        } else {
            orphan_baseline = Some(fds);
        }
    }
    println!(
        "process_export pixels={width}x{height} revisions={iterations} equivalent=true mismatched_channels=0 max_in_flight=3 exhaustion=true reuse=true"
    );
    println!(
        "independent_processes=true sync_file_both_directions=true consumer_exit_quarantined=true producer_exit_import_survives=true bounded_cleanup=true fd_delta_after_warmup={fd_delta} child_fd_delta=0"
    );
    println!(
        "export_pool={stats:?} elapsed_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}
fn ipc_fd_count() -> Result<usize> {
    Ok(std::fs::read_dir("/proc/self/fd")?.count())
}
struct Scene {
    session: Session,
    renderer: terminal_engine::wgpu_renderer::GpuRenderer,
    present: wgpu::Texture,
}
impl Scene {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: RenderOptions,
        columns: u32,
        rows: u32,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let mut session = Session::replay({
            let mut configured: SessionOptions = Default::default();
            configured.columns = columns;
            configured.rows = rows;
            configured.cell_width = options.cell_width;
            configured.cell_height = options.cell_height;
            configured.shell_integration = false;
            configured
        })?;
        session.feed(b"\x1b[?25l\x1b[44;97mGLYPHON CROSS-PROCESS DMA-BUF\x1b[0m\r\n\x1b[41m RED \x1b[42m GREEN \x1b[44m BLUE \x1b[0m\r\nUnicode: \xce\xbb \xe4\xb8\xad\r\n")?;
        let renderer = GpuResources::new(device, queue).renderer(options)?;
        let present = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("process export presentation"),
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
        Ok(Self {
            session,
            renderer,
            present,
        })
    }
    fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        revision: u32,
        rows: u32,
    ) -> Result<()> {
        self.session.feed(
            format!(
                "\x1b[{rows};1H\x1b[4{};93mREVISION {revision:08}\x1b[0m",
                revision % 2 + 1
            )
            .as_bytes(),
        )?;
        self.renderer.render(&mut self.session)?;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("process glyphon presentation"),
        });
        self.renderer.encode_present(&mut encoder, &self.present)?;
        queue.submit([encoder.finish()]);
        Ok(())
    }
}
