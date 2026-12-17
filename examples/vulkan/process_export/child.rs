use super::ipc::{LIMIT, configure, finish, limits, read_u64, write_u64};
use crate::{Result, diagnostic::Snapshot, sample::Sample};
use std::{
    io::Read,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
};
use terminal_engine::dmabuf::{
    native::{ConsumerFrame, ExportPool},
    transport::{Channel, Consumer, Producer},
    vulkan,
};
pub fn run(mode: &str, args: Vec<String>) -> Result<()> {
    if args.len() != 6 {
        return Err("invalid internal child arguments".into());
    }
    let node = &args[0];
    let width: u32 = args[1].parse()?;
    let height: u32 = args[2].parse()?;
    let _iterations: u32 = args[3].parse()?;
    // argv descriptors are inherited only by Running::spawn, owned exactly once.
    let fd: i32 = args[4].parse()?;
    let control_fd: i32 = args[5].parse()?;
    if fd < 3 || control_fd < 3 || fd == control_fd {
        return Err("invalid inherited descriptors".into());
    }
    let descriptor = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut control = unsafe { UnixStream::from_raw_fd(control_fd) };
    configure(&control)?;
    // Restore close-on-exec immediately, before any later process creation.
    for fd in [fd, control_fd] {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    let (device, queue) = pollster::block_on(vulkan::explicit_sync_device(Path::new(node)))?;
    let channel = Channel::new(
        descriptor,
        vulkan::device_uuid(&device)?,
        limits(width, height),
        LIMIT,
    )?;
    if mode == "--producer-exit" {
        let source = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("exiting producer storage"),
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
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let pixels = [17u8, 53, 211, 255].repeat(width as usize * height as usize);
        queue.write_texture(
            source.as_image_copy(),
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            source.size(),
        );
        let mut pool = unsafe { ExportPool::new(&device, &queue, width, height, 1) }?;
        let mut producer = Producer::new(channel);
        let lease = unsafe { pool.try_publish(&source, 1) }?.ok_or("missing exit slot")?;
        unsafe { producer.send(lease) }?;
        if read_u64(&mut control)? != 1 {
            return Err("consumer did not retain import".into());
        }
        finish(&device)?;
        drop(producer);
        drop(pool);
        return Ok(());
    }
    let compositor = Sample::new(&device, width, height);
    let mut consumer = Consumer::new(channel);
    if mode == "--abandon" {
        let descriptor = consumer.receive()?;
        let imported = unsafe { ConsumerFrame::acquire(descriptor, &device, &queue) }?;
        compositor.submit(&device, &queue, imported.texture());
        finish(&device)?;
        write_u64(&mut control, 1)?;
        // No consumer release or ownership return: producer must quarantine.
        drop(imported);
        return Ok(());
    }
    if mode != "--consumer" {
        return Err("unknown child mode".into());
    }
    let mut baseline = None;
    loop {
        let count = read_u64(&mut control)?;
        if count == 0 {
            break;
        }
        if count > 3 {
            return Err("child batch exceeds slots".into());
        }
        let mut imports = Vec::new();
        let mut snapshots = Vec::new();
        for _ in 0..count {
            let descriptor = consumer.receive()?;
            let imported = unsafe { ConsumerFrame::acquire(descriptor, &device, &queue) }?;
            compositor.submit(&device, &queue, imported.texture());
            snapshots.push(Snapshot::enqueue(&device, &queue, compositor.target()));
            imports.push(imported);
        }
        finish(&device)?;
        for snapshot in snapshots {
            let actual = snapshot.pixels()?;
            let mut expected = vec![0; actual.len()];
            control.read_exact(&mut expected)?;
            if actual != expected {
                let mismatches = actual
                    .iter()
                    .zip(expected)
                    .filter(|(a, b)| **a != *b)
                    .count();
                return Err(format!("cross-process pixel mismatch: channels={mismatches}").into());
            }
        }
        write_u64(&mut control, count)?;
        let mut released = Vec::new();
        for imported in imports {
            let info = imported.info();
            let release = imported.release()?;
            unsafe { consumer.release(info, release.fence()) }?;
            released.push(release);
        }
        finish(&device)?;
        for release in &mut released {
            if !release.reclaim() {
                return Err("consumer resources not retired".into());
            }
        }
        drop(released);
        let fds = std::fs::read_dir("/proc/self/fd")?.count();
        let delta = baseline.map_or(0, |baseline| fds.saturating_sub(baseline));
        if baseline.is_none() {
            baseline = Some(fds);
        }
        write_u64(&mut control, delta as u64)?;
    }
    Ok(())
}
