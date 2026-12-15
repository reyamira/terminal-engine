//! Small, real-hardware smoke for Vulkan, Metal and DX12; no window or native EGL.
use std::{sync::mpsc, time::Duration};
use terminal_engine::{
    Session, SessionOptions,
    wgpu_renderer::{GpuResources, Readback, RenderOptions, wgpu},
};

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

fn backend() -> Result<(wgpu::Backend, wgpu::Backends)> {
    let mut args = std::env::args().skip(1);
    let name = match args.next().as_deref() {
        None if cfg!(target_os = "macos") => "metal".to_owned(),
        None if cfg!(target_os = "windows") => "dx12".to_owned(),
        None => "vulkan".to_owned(),
        Some("--backend") => args
            .next()
            .ok_or("--backend requires vulkan, metal or dx12")?,
        Some("--help" | "-h") => {
            println!(
                "gpu_portability [--backend vulkan|metal|dx12]\nRequires a hardware GPU. Enable render-cpu,render-gpu to also check fresh-device policy rebinding. The smoke has a 60-second deadline."
            );
            std::process::exit(0);
        }
        Some(value) => return Err(format!("unknown argument: {value}").into()),
    };
    if args.next().is_some() {
        return Err("unexpected trailing argument".into());
    }
    match name.as_str() {
        "vulkan" => Ok((wgpu::Backend::Vulkan, wgpu::Backends::VULKAN)),
        "metal" => Ok((wgpu::Backend::Metal, wgpu::Backends::METAL)),
        "dx12" => Ok((wgpu::Backend::Dx12, wgpu::Backends::DX12)),
        _ => Err(format!("unsupported backend: {name}").into()),
    }
}

fn target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("portability consumer"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

#[cfg(feature = "render-cpu")]
fn rebind(
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    resources: &GpuResources,
    options: RenderOptions,
    session: &mut Session,
    baseline: &[u8],
) -> Result<()> {
    use terminal_engine::rendering::{GpuBackend, RenderPolicy, Renderer};
    let mut renderer = Renderer::new_with_gpu(
        RenderPolicy::Gpu,
        terminal_engine::rendering::RenderOptions {
            cpu: options,
            ..Default::default()
        },
        resources,
    )?;
    if renderer.render_rgba(&mut *session)?.rgba() != baseline {
        return Err("policy readback differs from direct rendering".into());
    }
    let notifier = resources.device_loss_notifier();
    let (send, receive) = mpsc::sync_channel(1);
    device.set_device_lost_callback(move |reason, message| {
        notifier.notify(reason, message);
        let _ = send.send(());
    });
    device.destroy();
    // A destroyed device may return an error while delivering its loss callback.
    let _ = device.poll(wgpu::PollType::Poll);
    receive.recv_timeout(Duration::from_secs(10))?;
    if resources.device_loss().is_none()
        || renderer.render_portable_texture(&mut *session).is_ok()
        || renderer.rebind_gpu(resources).is_ok()
    {
        return Err("destroyed device was not rejected".into());
    }
    let (fresh_device, fresh_queue) =
        pollster::block_on(adapter.request_device(&GpuResources::recommended_device_descriptor()))?;
    let fresh = GpuResources::new(&fresh_device, &fresh_queue);
    fresh.install_device_lost_callback();
    renderer.rebind_gpu(&fresh)?;
    if renderer.gpu_backend() != Some(GpuBackend::Portable)
        || renderer.fallback_reason().is_some()
        || renderer.render_rgba(&mut *session)?.rgba() != baseline
    {
        return Err("fresh-device rebind did not restore unchanged terminal pixels".into());
    }
    Ok(())
}

fn smoke(expected: wgpu::Backend, backends: wgpu::Backends) -> Result<()> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))?;
    let info = adapter.get_info();
    eprintln!("gpu_portability adapter: {info:?}");
    if info.backend != expected
        || !matches!(
            info.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        )
    {
        return Err(
            "requested backend did not provide a hardware GPU; software adapters cannot pass"
                .into(),
        );
    }
    let (device, queue) =
        pollster::block_on(adapter.request_device(&GpuResources::recommended_device_descriptor()))?;
    let resources = GpuResources::new(&device, &queue);
    resources.install_device_lost_callback();
    let options = RenderOptions {
        padding: 2,
        show_cursor: false,
        ..Default::default()
    };
    let mut session = Session::replay(SessionOptions {
        columns: 12,
        rows: 3,
        cell_width: options.cell_width,
        cell_height: options.cell_height,
        shell_integration: false,
        ..Default::default()
    })?;
    session
        .feed(b"\x1b[?25l\x1b[48;2;20;40;180m\x1b[2J\x1b[H\x1b[48;2;20;160;40mGPU text\x1b[0m")?;
    let (width, height) = options.dimensions(12, 3)?;
    let mut renderer = resources.renderer(options.clone())?;
    renderer.render(&mut session)?;
    let mut readback = Readback::new(&device, width, height)?;
    let baseline = readback.read(&device, &queue, renderer.native_texture())?;
    if baseline.len() != width as usize * height as usize * 4
        || !baseline.chunks_exact(4).all(|pixel| pixel[3] == 255)
        || !baseline
            .chunks_exact(4)
            .any(|pixel| pixel == [20, 40, 180, 255])
        || !baseline
            .chunks_exact(4)
            .any(|pixel| pixel == [20, 160, 40, 255])
        || !baseline.chunks_exact(4).any(|pixel| {
            pixel[..3] != [20, 40, 180] && pixel[..3] != [20, 160, 40] && pixel[0] > 100
        })
    {
        return Err("readback did not contain opaque terminal colors and rendered text".into());
    }

    // Unchanged rows must repaint after the caller replaces the output target.
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
        | wgpu::TextureUsages::COPY_SRC
        | wgpu::TextureUsages::COPY_DST
        | wgpu::TextureUsages::TEXTURE_BINDING;
    for _ in 0..2 {
        let external = target(
            &device,
            width,
            height,
            wgpu::TextureFormat::Rgba8Unorm,
            usage,
        );
        renderer.set_target(external.clone())?;
        renderer.render(&mut session)?;
        if renderer.native_texture() != &external
            || readback.read(&device, &queue, &external)? != baseline
        {
            return Err("external target rebind changed unchanged terminal pixels".into());
        }
    }
    renderer.use_internal_target()?;
    renderer.render(&mut session)?;
    if readback.read(&device, &queue, renderer.native_texture())? != baseline {
        return Err("internal target rebind changed terminal pixels".into());
    }

    // Exercise real backend shaders and RGBA/BGRA, linear/sRGB presentation.
    for format in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    ] {
        let consumer = target(
            &device,
            width,
            height,
            format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.encode_present(&mut encoder, &consumer)?;
        queue.submit([encoder.finish()]);
        let pixels = readback.read(&device, &queue, &consumer)?;
        if !pixels
            .iter()
            .zip(&baseline)
            .all(|(a, b)| a.abs_diff(*b) <= 1)
        {
            return Err(format!("presentation changed terminal pixels for {format:?}").into());
        }
    }
    drop(renderer);
    drop(readback);
    #[cfg(feature = "render-cpu")]
    rebind(
        &adapter,
        &device,
        &resources,
        options,
        &mut session,
        &baseline,
    )?;
    println!(
        "{}",
        serde_json::json!({
            "backend": format!("{:?}", info.backend),
            "adapter": info.name,
            "device_type": format!("{:?}", info.device_type),
            "vendor": info.vendor,
            "device": info.device,
            "readback": true,
            "target_rebind": true,
            "presentation_formats": 4,
            "fresh_device_rebind": cfg!(feature = "render-cpu"),
        })
    );
    Ok(())
}

fn main() -> Result<()> {
    let (expected, backends) = backend()?;
    // The deadline also bounds driver calls and readback waits without timeout APIs.
    let (cancel, receive) = mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        if receive.recv_timeout(Duration::from_secs(60)) == Err(mpsc::RecvTimeoutError::Timeout) {
            eprintln!("gpu_portability: 60-second hardware smoke deadline expired");
            std::process::exit(124);
        }
    });
    let result = smoke(expected, backends);
    let _ = cancel.send(());
    watchdog
        .join()
        .map_err(|_| "hardware smoke watchdog panicked")?;
    result
}
