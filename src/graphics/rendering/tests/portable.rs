use super::*;
use crate::wgpu_renderer::{DeviceLossNotifier, GpuResources, Readback, wgpu};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

fn amd_device() -> (wgpu::Device, wgpu::Queue) {
    pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .unwrap();
        let info = adapter.get_info();
        assert_ne!(
            info.device_type,
            wgpu::DeviceType::Cpu,
            "requires a real Vulkan GPU"
        );
        println!("portable policy GPU: {info:?}");
        adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .unwrap()
    })
}

#[test]
fn supplied_gpu_presents_views_and_recovers_from_real_device_loss() {
    let (device, queue) = amd_device();
    let notifications = Arc::new(AtomicUsize::new(0));
    let forwarding = Arc::new(OnceLock::<DeviceLossNotifier>::new());
    let callback_count = notifications.clone();
    let callback_forwarding = forwarding.clone();
    // Install the application's callback before creating resources: construction
    // and policy selection must not replace it.
    device.set_device_lost_callback(move |reason, message| {
        callback_count.fetch_add(1, Ordering::SeqCst);
        callback_forwarding.get().unwrap().notify(reason, message);
    });
    let resources = GpuResources::new(&device, &queue);
    assert!(forwarding.set(resources.device_loss_notifier()).is_ok());
    let mut renderer = Renderer::new_with_gpu(RenderPolicy::Auto, options(), &resources).unwrap();
    let mut strict =
        Renderer::new_with_gpu(RenderPolicy::Gpu, options(), &resources.clone()).unwrap();
    assert_eq!(renderer.backend(), Backend::Gpu);
    assert_eq!(renderer.gpu_backend(), Some(GpuBackend::Portable));
    assert!(renderer.fallback_reason().is_none());
    #[cfg(feature = "native-offscreen")]
    assert!(renderer.gpu().is_none());
    let mut session = make_session(&renderer);
    assert_eq!(
        renderer.render_texture(&mut session).err().unwrap().kind(),
        ErrorKind::Unsupported
    );
    let (cw, ch) = renderer.cell_size();
    let (width, height) = (6 * cw, 3 * ch);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("portable policy presentation"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    {
        let texture = renderer.render_portable_texture(&mut session).unwrap();
        assert_eq!(
            (texture.texture().width(), texture.texture().height()),
            (width, height)
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        texture.encode_present(&mut encoder, &target).unwrap();
        queue.submit([encoder.finish()]);
    }
    // Only this explicit consumer readback reads the presentation texture.
    let mut readback = Readback::new(&device, width, height).unwrap();
    let presented = readback.read(&device, &queue, &target).unwrap();
    let captured = renderer.render_rgba(&mut session).unwrap();
    assert_eq!(presented, captured.rgba());
    assert_eq!(pixel(&captured, cw / 2, ch / 2), &[201, 32, 48, 255]);
    assert_eq!(
        pixel(&captured, cw / 2, 2 * ch + ch / 2),
        &[25, 49, 200, 255]
    );
    let mut view = session.view().unwrap();
    view.select(SelectionInput {
        kind: "range".into(),
        column: 2,
        row: 0,
        end_column: Some(2),
        end_row: Some(0),
        rectangle: false,
    })
    .unwrap();
    let observer = renderer.render_rgba(&mut view).unwrap();
    assert_eq!(
        pixel(&observer, 2 * cw + cw / 2, ch / 2),
        &[54, 79, 115, 255]
    );
    let png = renderer.render_png(&mut view).unwrap();
    assert_eq!(
        tiny_skia::Pixmap::decode_png(&png).unwrap().data(),
        observer.rgba()
    );
    renderer.render_rgba(&mut session).unwrap();
    strict.render_rgba(&mut session).unwrap();

    let mut limited_options = options();
    limited_options.cpu.max_pixels = u64::from(cw * ch);
    let mut limited =
        Renderer::new_with_gpu(RenderPolicy::Auto, limited_options, &resources).unwrap();
    assert_eq!(
        limited.render_rgba(&mut session).err().unwrap().kind(),
        ErrorKind::LimitExceeded
    );
    assert_eq!(limited.backend(), Backend::Gpu);
    assert!(limited.fallback_reason().is_none());

    device.destroy();
    let _ = device.poll(wgpu::PollType::Poll);
    assert_eq!(notifications.load(Ordering::SeqCst), 1);
    assert!(resources.device_loss().is_some());
    assert_eq!(
        renderer
            .render_portable_texture(&mut session)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::DeviceLost
    );
    assert_eq!(renderer.backend(), Backend::Gpu);
    assert_eq!(
        strict.render_rgba(&mut session).err().unwrap().kind(),
        ErrorKind::DeviceLost
    );
    assert_eq!(strict.backend(), Backend::Gpu);
    let fallback = renderer.render_rgba(&mut session).unwrap();
    assert_eq!(renderer.backend(), Backend::Cpu);
    assert_eq!(renderer.gpu_backend(), None);
    assert_eq!(
        renderer.fallback_reason().unwrap().kind(),
        ErrorKind::DeviceLost
    );
    let diagnostic = renderer.fallback_diagnostic().unwrap();
    assert_eq!(diagnostic.gpu_backend, GpuBackend::Portable);
    assert_eq!(diagnostic.stage, FallbackStage::DeviceFailure);
    let diagnostic = diagnostic.clone();
    assert_eq!(pixel(&fallback, 5, 5), &[201, 32, 48, 255]);
    assert_eq!(
        renderer
            .render_portable_texture(&mut view)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::Unsupported
    );
    assert_eq!(
        Renderer::new_with_gpu(RenderPolicy::Gpu, options(), &resources)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::DeviceLost
    );
    assert_eq!(
        renderer.rebind_gpu(&resources).err().unwrap().kind(),
        ErrorKind::DeviceLost
    );
    assert_eq!(renderer.backend(), Backend::Cpu);
    assert!(renderer.fallback_reason().is_some());
    assert_eq!(renderer.fallback_diagnostic(), Some(&diagnostic));
    let mut cpu = Renderer::new_with_gpu(RenderPolicy::Cpu, options(), &resources).unwrap();
    assert_eq!(cpu.backend(), Backend::Cpu);
    assert_eq!(
        cpu.rebind_gpu(&resources).err().unwrap().kind(),
        ErrorKind::Unsupported
    );

    let (replacement_device, replacement_queue) = amd_device();
    let replacement = GpuResources::new(&replacement_device, &replacement_queue);
    replacement.install_device_lost_callback();
    renderer.rebind_gpu(&replacement).unwrap();
    strict.rebind_gpu(&replacement).unwrap();
    assert_eq!(renderer.gpu_backend(), Some(GpuBackend::Portable));
    assert!(renderer.fallback_reason().is_none());
    assert!(renderer.fallback_diagnostic().is_none());
    // Unchanged native sources must repaint fully on the fresh device.
    let recovered = renderer.render_rgba(&mut session).unwrap();
    assert_eq!(recovered.rgba(), captured.rgba());
    assert_eq!(
        strict.render_rgba(&mut view).unwrap().rgba(),
        observer.rgba()
    );
    replacement_device.destroy();
    let _ = replacement_device.poll(wgpu::PollType::Poll);
    assert!(replacement.device_loss().is_some());
    renderer.render_rgba(&mut session).unwrap();
    assert_eq!(renderer.backend(), Backend::Cpu);
}

#[test]
fn captures_follow_changes_rebinds_and_escaped_texture_writes() -> Result<()> {
    let (device, queue) = amd_device();
    let resources = GpuResources::new(&device, &queue);
    let mut renderer = Renderer::new_with_gpu(RenderPolicy::Gpu, options(), &resources)?;
    let mut session = make_session(&renderer);
    let original = renderer.render_rgba(&mut session)?;
    assert_eq!(renderer.render_rgba(&mut session)?.rgba(), original.rgba());
    session.feed(b"\x1b[1;1H\x1b[48;2;10;220;30m ")?;
    let changed = renderer.render_rgba(&mut session)?;
    assert_eq!(pixel(&changed, 5, 5), &[10, 220, 30, 255]);
    assert_eq!(pixel(&original, 5, 5), &[201, 32, 48, 255]);
    renderer.rebind_gpu(&resources)?;
    assert_eq!(renderer.render_rgba(&mut session)?.rgba(), changed.rgba());
    let mut larger = Session::replay(SessionOptions {
        columns: 8,
        rows: 4,
        shell_integration: false,
        ..Default::default()
    })?;
    larger.feed(b"\x1b[?25l")?;
    let resized = renderer.render_rgba(&mut larger)?;
    let (cw, ch) = renderer.cell_size();
    assert_eq!((resized.width(), resized.height()), (8 * cw, 4 * ch));
    let texture = renderer
        .render_portable_texture(&mut larger)?
        .texture()
        .clone();
    let mut readback = Readback::new(&device, texture.width(), texture.height())?;
    for color in [[10, 20, 30, 255], [70, 60, 50, 255]] {
        let data = color.repeat(texture.width() as usize * texture.height() as usize);
        queue.write_texture(
            texture.as_image_copy(),
            &data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(texture.width() * 4),
                rows_per_image: Some(texture.height()),
            },
            texture.size(),
        );
        assert_eq!(readback.read(&device, &queue, &texture)?, data);
        assert_eq!(renderer.render_rgba(&mut larger)?.rgba(), data);
    }
    renderer.rebind_gpu(&resources)?;
    renderer.render_rgba(&mut larger)?;
    // This second escape route also permits writes through cloned handles.
    let texture = renderer.portable_gpu().unwrap().native_texture().clone();
    let data = [90, 80, 70, 255].repeat(texture.width() as usize * texture.height() as usize);
    queue.write_texture(
        texture.as_image_copy(),
        &data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(texture.width() * 4),
            rows_per_image: Some(texture.height()),
        },
        texture.size(),
    );
    assert_eq!(renderer.render_rgba(&mut larger)?.rgba(), data);
    Ok(())
}
