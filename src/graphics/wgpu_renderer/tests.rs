use super::*;
use crate::{Session, SessionOptions};

pub(crate) fn native_device() -> Result<(wgpu::Device, wgpu::Queue)> {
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
            .map_err(gpu_error)?;
        let info = adapter.get_info();
        assert_ne!(
            info.device_type,
            wgpu::DeviceType::Cpu,
            "test requires a real Vulkan GPU"
        );
        adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .map_err(gpu_error)
    })
}

pub(super) fn target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("independent compositor target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format,
        usage,
        view_formats: &[],
    })
}

#[test]
fn native_texture_consumers_rebind_resize_and_present_on_the_existing_device() -> Result<()> {
    let (device, queue) = native_device()?;
    let resources = GpuResources::new(&device, &queue);
    let options = RenderOptions {
        cell_width: 10,
        cell_height: 22,
        padding: 3,
        ..Default::default()
    };
    let mut session = Session::replay(SessionOptions {
        columns: 16,
        rows: 3,
        cell_width: 10,
        cell_height: 22,
        shell_integration: false,
        ..Default::default()
    })?;
    session.feed(b"\x1b[?25l\x1b[41mGPU consumer\x1b[0m")?;
    let mut renderer = resources.renderer(options.clone())?;
    renderer.render(&mut session)?;
    let (width, height) = options.dimensions(16, 3)?;
    assert_eq!(
        (
            renderer.native_texture().width(),
            renderer.native_texture().height()
        ),
        (width, height)
    );
    let mut readback = Readback::new(&device, width, height)?;
    let baseline = readback.read(&device, &queue, renderer.native_texture())?;
    assert!(
        baseline
            .chunks_exact(4)
            .any(|pixel| u16::from(pixel[0]) > u16::from(pixel[1]) + 30)
    );
    assert!(baseline.chunks_exact(4).all(|pixel| pixel[3] == 255));

    // The consumer creates its own texture and submits its own GPU copy.
    let consumer = target(
        &device,
        width,
        height,
        FORMAT,
        wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_texture(
        renderer.native_texture().as_image_copy(),
        consumer.as_image_copy(),
        consumer.size(),
    );
    queue.submit([encoder.finish()]);
    assert_eq!(readback.read(&device, &queue, &consumer)?, baseline);

    // Rebinding must repaint unchanged terminal rows into the new texture.
    for _ in 0..2 {
        let external = target(&device, width, height, FORMAT, TARGET_USAGE);
        renderer.set_target(external.clone())?;
        renderer.render(&mut session)?;
        assert_eq!(renderer.native_texture(), &external);
        assert_eq!(readback.read(&device, &queue, &external)?, baseline);
    }
    for format in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    ] {
        let presented = target(
            &device,
            width,
            height,
            format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.encode_present(&mut encoder, &presented)?;
        queue.submit([encoder.finish()]);
        let pixels = readback.read(&device, &queue, &presented)?;
        assert!(
            pixels
                .iter()
                .zip(&baseline)
                .all(|(a, b)| a.abs_diff(*b) <= 1),
            "presentation changed terminal colors for {format:?}"
        );
    }

    // Abandoned commands do not establish a retained-pixel baseline.
    session.feed(b"\r\x1b[42mnew frame\x1b[K")?;
    let mut abandoned = device.create_command_encoder(&Default::default());
    renderer.encode(&mut session, &mut abandoned)?;
    drop(abandoned);
    renderer.invalidate();
    renderer.render(&mut session)?;
    let changed = readback.read(&device, &queue, renderer.native_texture())?;
    assert_ne!(changed, baseline);
    let mut independent = resources.renderer(options.clone())?;
    independent.render(&mut session)?;
    assert_eq!(
        readback.read(&device, &queue, independent.native_texture())?,
        changed
    );

    // A stale caller target returns a geometry error; it is never silently resized.
    session.resize(20, 4, 10, 22)?;
    assert_eq!(
        renderer.render(&mut session).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    let (width, height) = options.dimensions(20, 4)?;
    let resized = target(&device, width, height, FORMAT, TARGET_USAGE);
    renderer.set_target(resized.clone())?;
    renderer.render(&mut session)?;
    let mut resized_readback = Readback::new(&device, width, height)?;
    let resized_pixels = resized_readback.read(&device, &queue, &resized)?;
    independent.render(&mut session)?;
    assert_eq!(
        resized_readback.read(&device, &queue, independent.native_texture())?,
        resized_pixels
    );
    renderer.use_internal_target()?;
    renderer.render(&mut session)?;
    assert_ne!(renderer.native_texture(), &resized);
    assert_eq!(
        resized_readback.read(&device, &queue, renderer.native_texture())?,
        resized_pixels
    );

    let missing_usage = target(
        &device,
        width,
        height,
        FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    assert_eq!(
        renderer.set_target(missing_usage).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    let wrong_format = target(
        &device,
        width,
        height,
        wgpu::TextureFormat::Bgra8Unorm,
        TARGET_USAGE,
    );
    assert_eq!(
        renderer.set_target(wrong_format).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    let wrong_size = target(
        &device,
        width - 1,
        height,
        FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let mut encoder = device.create_command_encoder(&Default::default());
    assert_eq!(
        renderer
            .encode_present(&mut encoder, &wrong_size)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    Ok(())
}

#[test]
fn image_layers_reappear_and_resize_without_stale_pixels() -> Result<()> {
    let (device, queue) = native_device()?;
    let resources = GpuResources::new(&device, &queue);
    let options = RenderOptions {
        cell_width: 10,
        cell_height: 22,
        padding: 3,
        show_cursor: false,
        ..Default::default()
    };
    let mut session = Session::replay(SessionOptions {
        columns: 4,
        rows: 2,
        cell_width: 10,
        cell_height: 22,
        shell_integration: false,
        ..Default::default()
    })?;
    session.set_theme(&crate::Theme {
        background: Some(0),
        ..Default::default()
    })?;
    session.feed(b"\x1b[?25l\x1b[2J")?;
    let mut renderer = resources.renderer(options.clone())?;
    let mut external = resources.renderer(options.clone())?;
    for (index, input) in [
        "\x1b[1;1H\x1b_Ga=T,f=32,s=1,v=1,c=2,r=1,z=-1,i=7,q=2;/wAA/w==\x1b\\",
        "\x1b_Ga=d,d=A,q=2\x1b\\",
        "\x1b[1;1H\x1b_Ga=T,f=32,s=1,v=1,c=2,r=1,z=1,i=8,q=2;/wAAgA==\x1b\\",
        "",
        "\x1b_Ga=d,d=A,q=2\x1b\\",
    ]
    .into_iter()
    .enumerate()
    {
        if index == 3 {
            session.resize(6, 3, 10, 22)?;
        }
        session.feed(input.as_bytes())?;
        renderer.render(&mut session)?;
        let mut fresh = resources.renderer(options.clone())?;
        fresh.render(&mut session)?;
        let texture = renderer.native_texture();
        let mut readback = Readback::new(&device, texture.width(), texture.height())?;
        let pixels = readback.read(&device, &queue, texture)?;
        assert_eq!(
            pixels,
            readback.read(&device, &queue, fresh.native_texture())?,
            "retained image layer differs after transition {index}",
        );
        if external.native_texture().size() != texture.size() {
            external.set_target(target(
                &device,
                texture.width(),
                texture.height(),
                FORMAT,
                TARGET_USAGE,
            ))?;
        }
        external.render(&mut session)?;
        assert_eq!(
            pixels,
            readback.read(&device, &queue, external.native_texture())?,
            "external image target differs after transition {index}",
        );
        let sample = ((5 + options.padding) * texture.width() + 5 + options.padding) as usize * 4;
        assert_eq!(
            &pixels[sample..sample + 4],
            if index == 1 || index == 4 {
                &[0, 0, 0, 255]
            } else if index == 0 {
                &[255, 0, 0, 255]
            } else {
                &[188, 0, 0, 255]
            },
            "image was not added or removed at transition {index}",
        );
    }
    Ok(())
}

#[test]
fn gpu_errors_retain_recovery_category_and_source() {
    use std::error::Error as _;
    let lost = gpu_error(wgpu::hal::DeviceError::Lost);
    assert_eq!(lost.kind(), ErrorKind::DeviceLost);
    assert!(lost.source().unwrap().is::<wgpu::hal::DeviceError>());
    let memory = gpu_error(wgpu::hal::DeviceError::OutOfMemory);
    assert_eq!(memory.kind(), ErrorKind::OutOfMemory);
    let timeout = gpu_error(wgpu::PollError::Timeout);
    assert_eq!(timeout.kind(), ErrorKind::Timeout);
    assert!(timeout.source().unwrap().is::<wgpu::PollError>());
    assert_eq!(
        gpu_error(glyphon::PrepareError::AtlasFull).kind(),
        ErrorKind::LimitExceeded
    );
    assert_eq!(
        gpu_error(glyphon::RenderError::ScreenResolutionChanged).kind(),
        ErrorKind::State
    );
    assert_eq!(
        gpu_error(wgpu::PollError::WrongSubmissionIndex(2, 1)).kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        gpu_error(wgpu::PollError::CantWait).kind(),
        ErrorKind::Unsupported
    );
}
