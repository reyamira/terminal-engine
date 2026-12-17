//! Small, real-hardware smoke for Vulkan, Metal and DX12; no window or native EGL.
use std::{sync::mpsc, time::Duration};
use terminal_engine::{
    Session, SessionOptions,
    wgpu_renderer::{GpuRenderer, GpuResources, Readback, RenderOptions, wgpu},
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

fn check_presentation(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &GpuRenderer,
    readback: &mut Readback,
    baseline: &[u8],
) -> Result<()> {
    for format in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    ] {
        let consumer = target(
            device,
            renderer.native_texture().width(),
            renderer.native_texture().height(),
            format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.encode_present(&mut encoder, &consumer)?;
        queue.submit([encoder.finish()]);
        let pixels = readback.read(device, queue, &consumer)?;
        if !pixels
            .iter()
            .zip(baseline)
            .all(|(a, b)| a.abs_diff(*b) <= 1)
        {
            return Err(format!("presentation changed terminal pixels for {format:?}").into());
        }
    }
    Ok(())
}

fn transparent_smoke(
    resources: &GpuResources,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    options: &RenderOptions,
) -> Result<()> {
    let mut options = options.clone();
    options.appearance.background_opacity = 0.5;
    options.appearance.background_opacity_cells = true;
    let mut session = Session::replay(SessionOptions {
        columns: 24,
        rows: 7,
        cell_width: options.cell_width,
        cell_height: options.cell_height,
        shell_integration: false,
        ..Default::default()
    })?;
    session.feed(
        concat!(
            "\x1b[?25l\x1b[?2027h\x1b[0m\x1b[2J\x1b[H",
            "\x1b[38;2;245;230;210m\x1b[4:1mA\x1b[4:2mB\x1b[4:3mC\x1b[4:4mD\x1b[4:5mE",
            "\x1b[0m\x1b[2;1H\x1b[1;3;9;53;48;2;30;70;110mffi e\u{301}",
            "\x1b[0m\x1b[3;1Hالعربية 日本 ❤\u{fe0e}",
            "\x1b[0m\x1b[4;1H❤\u{fe0f} 👩\u{200d}💻 👍🏽",
            "\x1b[0m\x1b[5;1Hनमस्ते क्षि",
            "\x1b[0m\x1b[7;1H\x1b[2;4:3mretained",
        )
        .as_bytes(),
    )?;
    let (width, height) = options.dimensions(24, 7)?;
    let mut renderer = resources.renderer(options.clone())?;
    let mut readback = Readback::new(device, width, height)?;
    renderer.render(&mut session)?;
    let baseline = readback.read(device, queue, renderer.native_texture())?;
    if baseline[3] != 128 || !baseline.chunks_exact(4).any(|pixel| pixel[3] > 128) {
        return Err(
            "transparent fixture did not contain background alpha and foreground coverage".into(),
        );
    }
    // Require ink in each script row, not just somewhere in the complete frame.
    // Missing-glyph boxes can pass this probe; font coverage needs separate review.
    for row in 0..5 {
        let start = ((options.padding + row * options.cell_height) * width * 4) as usize;
        let end = start + (options.cell_height * width * 4) as usize;
        if !baseline[start..end]
            .chunks_exact(4)
            .any(|pixel| pixel[3] > 128)
        {
            return Err(format!("Unicode fixture row {row} has no visible ink").into());
        }
    }
    renderer.render(&mut session)?;
    if readback.read(device, queue, renderer.native_texture())? != baseline {
        return Err("unchanged transparent fixture changed retained output".into());
    }
    session.feed(b"\x1b[0m\x1b[7;1H\x1b[2K\x1b[38;2;40;220;90mupdated")?;
    renderer.render(&mut session)?;
    let updated = readback.read(device, queue, renderer.native_texture())?;
    let unchanged_end = ((options.padding + 6 * options.cell_height) * width * 4) as usize;
    if updated == baseline || updated[..unchanged_end] != baseline[..unchanged_end] {
        return Err("transparent sparse update changed unchanged rows or missed its update".into());
    }
    let mut fresh = resources.renderer(options.clone())?;
    fresh.render(&mut session)?;
    if readback.read(device, queue, fresh.native_texture())? != updated {
        return Err("retained transparent output differs from a fresh renderer".into());
    }
    drop(fresh);
    resources.trim_caches()?;
    if resources.memory_usage().cache_bytes != 0 {
        return Err("shared cache trimming retained CPU cache payloads".into());
    }
    renderer.render(&mut session)?;
    if readback.read(device, queue, renderer.native_texture())? != updated {
        return Err("glyph cache trimming changed transparent output".into());
    }
    let external = target(
        device,
        width,
        height,
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    renderer.set_target(external)?;
    renderer.render(&mut session)?;
    if readback.read(device, queue, renderer.native_texture())? != updated {
        return Err("external target replacement changed transparent output".into());
    }
    check_presentation(device, queue, &renderer, &mut readback, &updated)?;
    #[cfg(feature = "render-cpu")]
    {
        use terminal_engine::headless::{ImeAttribute, ImeComposition, ImeStyle, Renderer};
        let mut target = Renderer::new(options.clone())?.target();
        let cpu = target.render_session(&mut session)?;
        compare_pixels(cpu.rgba(), &updated)?;
        let preedit = ImeComposition {
            text: "e\u{301}日本".into(),
            attributes: vec![ImeAttribute {
                range: 0..3,
                style: ImeStyle {
                    foreground: Some(0x90ee90),
                    bold: true,
                    ..Default::default()
                },
            }],
            selection: Some(3..6),
            caret: Some(6),
        };
        target.set_composition(Some(preedit.clone()))?;
        renderer.set_composition(Some(preedit.clone()))?;
        renderer.render(&mut session)?;
        let composed = readback.read(device, queue, renderer.native_texture())?;
        compare_pixels(target.render_session(&mut session)?.rgba(), &composed)?;
        if composed == updated
            || target.ime_rect().is_none()
            || target.ime_rect() != renderer.ime_rect()
        {
            return Err("IME paint or candidate anchor diverged".into());
        }
        let invalid = ImeComposition {
            caret: Some(1),
            ..preedit.clone()
        };
        if target.set_composition(Some(invalid.clone())).is_ok()
            || renderer.set_composition(Some(invalid)).is_ok()
        {
            return Err("IME accepted a caret inside a combining grapheme".into());
        }
        renderer.render(&mut session)?;
        if readback.read(device, queue, renderer.native_texture())? != composed {
            return Err("invalid composition replaced the working overlay".into());
        }
        session.feed(b"\x1b[6;24H")?;
        renderer.render(&mut session)?;
        let edge = readback.read(device, queue, renderer.native_texture())?;
        compare_pixels(target.render_session(&mut session)?.rgba(), &edge)?;
        let rect = renderer.ime_rect().ok_or("right-edge IME has no anchor")?;
        if target.ime_rect() != Some(rect)
            || rect.x != options.padding + 22 * options.cell_width
            || rect.y != options.padding + 5 * options.cell_height
        {
            return Err("right-edge IME did not preserve its caret cell".into());
        }
        let overflow = ImeComposition {
            text: "界".repeat(30),
            caret: Some(45),
            ..Default::default()
        };
        target.set_composition(Some(overflow.clone()))?;
        renderer.set_composition(Some(overflow))?;
        renderer.render(&mut session)?;
        let clipped = readback.read(device, queue, renderer.native_texture())?;
        compare_pixels(target.render_session(&mut session)?.rgba(), &clipped)?;
        if renderer.ime_rect() != Some(rect) || target.ime_rect() != Some(rect) {
            return Err("long IME did not scroll by complete wide graphemes".into());
        }
        resources.trim_caches()?;
        renderer.render(&mut session)?;
        if readback.read(device, queue, renderer.native_texture())? != clipped {
            return Err("cache trimming changed clipped composition".into());
        }
        for (text, column) in [("❤\u{fe0e}", 23), ("❤\u{fe0f}", 22)] {
            let presentation = ImeComposition {
                text: text.into(),
                caret: Some(0),
                ..Default::default()
            };
            target.set_composition(Some(presentation.clone()))?;
            renderer.set_composition(Some(presentation))?;
            renderer.render(&mut session)?;
            let pixels = readback.read(device, queue, renderer.native_texture())?;
            compare_pixels(target.render_session(&mut session)?.rgba(), &pixels)?;
            let anchor = renderer
                .ime_rect()
                .ok_or("presentation IME lost its anchor")?;
            if anchor.x != options.padding + column * options.cell_width
                || target.ime_rect() != Some(anchor)
            {
                return Err("IME variation selector used the wrong terminal width".into());
            }
        }
        target.cancel_composition();
        renderer.cancel_composition();
        renderer.render(&mut session)?;
        if readback.read(device, queue, renderer.native_texture())? != updated {
            return Err("composition cancellation left stale pixels".into());
        }
        compare_pixels(target.render_session(&mut session)?.rgba(), &updated)?;
    }
    Ok(())
}

#[cfg(feature = "render-cpu")]
fn compare_pixels(cpu: &[u8], gpu: &[u8]) -> Result<()> {
    if cpu.len() != gpu.len() {
        return Err("CPU and GPU dimensions diverged".into());
    }
    // CPU screenshots are straight alpha; compare the GPU's premultiplied contract.
    let maximum = cpu
        .chunks_exact(4)
        .zip(gpu.chunks_exact(4))
        .flat_map(|(cpu, gpu)| {
            let alpha = u16::from(cpu[3]);
            [
                ((u16::from(cpu[0]) * alpha + 127) / 255) as u8,
                ((u16::from(cpu[1]) * alpha + 127) / 255) as u8,
                ((u16::from(cpu[2]) * alpha + 127) / 255) as u8,
                cpu[3],
            ]
            .into_iter()
            .zip(gpu)
            .map(|(a, b)| a.abs_diff(*b))
        })
        .max()
        .unwrap_or(0);
    if maximum > 4 {
        return Err(
            format!("transparent CPU/GPU fixture exceeds four byte levels: {maximum}").into(),
        );
    }
    Ok(())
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
            cpu: options.clone(),
            ..Default::default()
        },
        resources,
    )?;
    let policy = terminal_engine::rendering::RenderOptions {
        cpu: options,
        ..Default::default()
    };
    let mut auto = Renderer::new_with_gpu(RenderPolicy::Auto, policy.clone(), resources)?;
    let mut cpu = Renderer::new(RenderPolicy::Cpu, policy)?;
    if auto.gpu_backend() != Some(GpuBackend::Portable) {
        return Err("Auto policy did not start on the hardware GPU".into());
    }
    if renderer.render_rgba(&mut *session)?.rgba() != baseline {
        return Err("policy readback differs from direct rendering".into());
    }
    let notifier = resources.device_loss_notifier();
    let (send, receive) = mpsc::sync_channel(1);
    device.set_device_lost_callback(move |reason, message| {
        notifier.notify(reason, message);
        let _ = send.try_send(());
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
    if auto.render_portable_texture(&mut *session).is_ok() {
        return Err("Auto texture request hid device loss".into());
    }
    let fallback = auto.render_rgba(&mut *session)?;
    if auto.backend() != terminal_engine::rendering::Backend::Cpu
        || auto.fallback_reason().is_none()
        || fallback.rgba() != cpu.render_rgba(&mut *session)?.rgba()
        || auto.rebind_gpu(resources).is_ok()
    {
        return Err("Auto fallback or stale-device rejection failed".into());
    }
    let (fresh_device, fresh_queue) =
        pollster::block_on(adapter.request_device(&GpuResources::recommended_device_descriptor()))?;
    let fresh = GpuResources::new(&fresh_device, &fresh_queue);
    fresh.install_device_lost_callback();
    renderer.rebind_gpu(&fresh)?;
    auto.rebind_gpu(&fresh)?;
    if renderer.gpu_backend() != Some(GpuBackend::Portable)
        || renderer.fallback_reason().is_some()
        || renderer.render_rgba(&mut *session)?.rgba() != baseline
        || auto.gpu_backend() != Some(GpuBackend::Portable)
        || auto.fallback_reason().is_some()
        || auto.render_rgba(&mut *session)?.rgba() != baseline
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
    check_presentation(&device, &queue, &renderer, &mut readback, &baseline)?;
    drop(renderer);
    drop(readback);
    for scale in [1.0_f32, 1.5, 2.0] {
        let mut scaled = options.clone();
        scaled.font_size *= scale;
        scaled.baseline *= scale;
        scaled.cell_width = (scaled.cell_width as f32 * scale).round() as u32;
        scaled.cell_height = (scaled.cell_height as f32 * scale).round() as u32;
        scaled.padding = (scaled.padding as f32 * scale).round() as u32;
        transparent_smoke(&resources, &device, &queue, &scaled)?;
        if resources.memory_usage().total_bytes() != 0 {
            return Err("released scaled renderers retained shared payloads".into());
        }
    }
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
            "transparent_presentation_formats": 4,
            "transparent_retention": true,
            "unicode_and_decorations": true,
            "pixel_scales": [1.0, 1.5, 2.0],
            "emoji_and_complex_scripts": true,
            "released_shared_payloads": true,
            "cache_trim": true,
            "cpu_parity": cfg!(feature = "render-cpu"),
            "rich_ime_parity": cfg!(feature = "render-cpu"),
            "ime_clipping_and_invalid_input": cfg!(feature = "render-cpu"),
            "fresh_device_rebind": cfg!(feature = "render-cpu"),
            "auto_cpu_fallback": cfg!(feature = "render-cpu"),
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
