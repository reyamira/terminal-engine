use super::{Args, Deadline, Result, colored, resources, session, update};
use std::sync::mpsc;
use terminal_engine::{
    EglDevice, NativeGpuRenderer as EglRenderer, SelectionInput,
    dmabuf::vulkan,
    rendering::{Backend, GpuBackend, RenderOptions as PolicyOptions, RenderPolicy, Renderer},
    wgpu_renderer::{GpuResources, RenderOptions, wgpu},
};

fn select(view: &mut terminal_engine::View, selected: bool) -> Result<()> {
    if selected {
        view.select(SelectionInput {
            kind: "range".into(),
            column: 0,
            row: 0,
            end_column: Some(4),
            end_row: Some(0),
            rectangle: false,
        })?;
    } else {
        view.clear_selection()?;
    }
    Ok(())
}

pub(super) fn views(
    args: &Args,
    egl: Option<&EglDevice>,
    shared: Option<&GpuResources>,
    options: &RenderOptions,
    batch: usize,
    deadline: &Deadline,
    report: &mut resources::Report<'_>,
) -> Result<()> {
    for round in 0..args.rounds {
        deadline.remaining()?;
        let mut source = session((options.cell_width, options.cell_height))?;
        // Keep all views alive together: selection and retained scene state must
        // not migrate between renderers sharing a source or GPU resources.
        let mut portable = Vec::with_capacity(args.views);
        let mut native = Vec::with_capacity(args.views);
        for index in 0..args.views {
            if let Some(shared) = shared.filter(|_| args.workload.portable()) {
                portable.push((source.view()?, shared.renderer(options.clone())?));
            }
            if let Some(egl) = egl {
                // SAFETY: EGL and every renderer remain on this thread. The host
                // device outlives every renderer and its consumer context.
                let renderer =
                    unsafe { EglRenderer::from_egl("DejaVu Sans Mono", 12.0, egl.handles())? };
                let identity = renderer.graphics_info()?.to_string();
                if ["llvmpipe", "softpipe", "software"]
                    .iter()
                    .any(|name| identity.to_lowercase().contains(name))
                {
                    return Err(format!("EGL is not a hardware renderer: {identity}").into());
                }
                if batch == 0 && round == 0 && index == 0 {
                    println!("egl={identity}");
                }
                let host = renderer.create_host()?;
                // Tuple drop order closes the consumer before the producer on errors.
                native.push((source.view()?, host, renderer, 0));
            }
        }
        let mut previous = Vec::new();
        let mut previous_native = Vec::new();
        for step in 0..args.resize_steps {
            deadline.remaining()?;
            let dimensions = update(&mut source, (options.cell_width, options.cell_height), step)?;
            let mut portable_pixels = Vec::new();
            let mut native_pixels = Vec::new();
            for (index, (view, renderer)) in portable.iter_mut().enumerate() {
                select(view, index % 2 == 0)?;
                renderer.render(&mut *view)?;
                let texture = renderer.native_texture();
                if (texture.width(), texture.height()) != dimensions {
                    return Err("portable view kept a stale size".into());
                }
                if step + 1 == args.resize_steps {
                    let mut readback = terminal_engine::wgpu_renderer::Readback::new(
                        renderer.device(),
                        dimensions.0,
                        dimensions.1,
                    )?;
                    let pixels = readback.read(renderer.device(), renderer.queue(), texture)?;
                    let red = if step % 2 == 0 { 201 } else { 150 };
                    if pixels.get(pixels.len().saturating_sub(4)..) != Some(&[red, 32, 48, 255]) {
                        return Err("portable resize left stale background pixels".into());
                    }
                    colored(&pixels)?;
                    portable_pixels.push(pixels);
                }
            }
            for (index, (view, host, renderer, generation)) in native.iter_mut().enumerate() {
                select(view, index % 2 == 0)?;
                let metrics = renderer.metrics();
                let mut frame = view
                    .render_gpu(renderer)?
                    .ok_or("EGL dropped a changed view")?;
                let info = frame.info();
                let expected = (
                    dimensions.0 / options.cell_width * metrics.width,
                    dimensions.1 / options.cell_height * metrics.height,
                );
                if (info.width, info.height) != expected
                    || info.generation <= *generation
                    || info.texture == 0
                {
                    return Err(format!("EGL stale frame metadata: {info:?}").into());
                }
                *generation = info.generation;
                host.present(&mut frame)?;
                frame.release()?;
                if step + 1 == args.resize_steps {
                    let pixels = host.readback()?;
                    if (pixels.width, pixels.height) != expected {
                        return Err("EGL consumer size mismatch".into());
                    }
                    colored(pixels.data)?;
                    let red = if step % 2 == 0 { 201 } else { 150 };
                    if pixels.data.get(..4) != Some(&[red, 32, 48, 255]) {
                        return Err("EGL resize left stale background pixels".into());
                    }
                    native_pixels.push(pixels.data.to_vec());
                }
            }
            if step + 1 == args.resize_steps {
                for pixels in [&mut portable_pixels, &mut native_pixels] {
                    if pixels.is_empty() {
                        continue;
                    }
                    if pixels[0] == pixels[1] {
                        return Err("view selection did not produce independent GPU output".into());
                    }
                    for index in 2..args.views {
                        if pixels[index] != pixels[index % 2] {
                            return Err(
                                "views sharing selection state rendered different pixels".into()
                            );
                        }
                    }
                }
                previous = portable_pixels.pop().unwrap_or_default();
                previous_native = native_pixels.pop().unwrap_or_default();
            }
        }
        report.stage(
            Some(batch),
            "views_retained",
            resources::Snapshot::capture(&args.node)?,
        )?;
        // A surviving observer must still render after its peers disappear.
        source.feed(b"\x1b[1;1H\x1b[43;30mSURVIVING VIEW UPDATED\x1b[0m")?;
        if let Some((mut survivor, mut renderer)) = portable.pop() {
            drop(portable);
            renderer.render(&mut survivor)?;
            let texture = renderer.native_texture();
            let mut readback = terminal_engine::wgpu_renderer::Readback::new(
                renderer.device(),
                texture.width(),
                texture.height(),
            )?;
            if readback.read(renderer.device(), renderer.queue(), texture)? == previous {
                return Err("surviving view did not receive source changes".into());
            }
        }
        for (index, (mut view, mut host, mut renderer, generation)) in
            native.into_iter().enumerate()
        {
            let survives = index + 1 == args.views;
            if survives {
                let mut frame = view
                    .render_gpu(&mut renderer)?
                    .ok_or("surviving EGL view dropped a changed frame")?;
                if frame.info().generation <= generation {
                    return Err("surviving EGL generation did not advance".into());
                }
                host.present(&mut frame)?;
                frame.release()?;
                if host.readback()?.data == previous_native {
                    return Err("surviving EGL view did not receive source changes".into());
                }
            }
            let stats = renderer.stats()?;
            if stats.failures != 0
                || stats.leases != stats.releases
                || stats.skipped != 0
                || stats.readbacks != 0
                || host.presentations() != (args.resize_steps + usize::from(survives)) as u64
            {
                return Err(format!("EGL lifecycle counters failed: {stats:?}").into());
            }
            host.close()?;
            renderer.close()?;
        }
    }
    Ok(())
}

pub(super) fn device_loss(
    args: &Args,
    options: &RenderOptions,
    deadline: &Deadline,
    batch: usize,
    report: &mut resources::Report<'_>,
) -> Result<()> {
    deadline.remaining()?;
    let (device, queue) = pollster::block_on(vulkan::explicit_sync_device(&args.node))?;
    let resources = GpuResources::new(&device, &queue);
    let notifier = resources.device_loss_notifier();
    let (send, receive) = mpsc::sync_channel(1);
    device.set_device_lost_callback(move |reason, message| {
        notifier.notify(reason, message);
        let _ = send.try_send(());
    });
    let policy = {
        let mut configured: PolicyOptions = Default::default();
        configured.cpu = options.clone();
        configured
    };
    let mut auto = Renderer::new_with_gpu(RenderPolicy::Auto, policy.clone(), &resources)?;
    let mut strict = Renderer::new_with_gpu(RenderPolicy::Gpu, policy.clone(), &resources)?;
    if auto.gpu_backend() != Some(GpuBackend::Portable) {
        return Err("Auto did not start on WGPU".into());
    }
    let mut source = session(auto.cell_size())?;
    update(&mut source, auto.cell_size(), 0)?;
    let mut view = source.view()?;
    select(&mut view, true)?;
    let before = auto.render_rgba(&mut source)?;
    let selected = strict.render_rgba(&mut view)?;
    colored(before.rgba())?;
    if before.rgba() == selected.rgba() {
        return Err("loss fixture has no independent selection".into());
    }
    deadline.finish(&device)?;
    // This destroys the actual wgpu/Vulkan logical device. It is not a notifier
    // injection or a fake reset; the callback forwards the real loss event.
    device.destroy();
    let _ = device.poll(wgpu::PollType::Poll);
    receive.recv_timeout(deadline.remaining()?)?;
    if resources.device_loss().is_none() {
        return Err("real device loss was not recorded".into());
    }
    if auto.render_portable_texture(&mut source).is_ok()
        || auto.backend() != Backend::Gpu
        || strict.render_rgba(&mut view).is_ok()
        || strict.backend() != Backend::Gpu
    {
        return Err("texture/strict GPU requests hid device loss".into());
    }
    let fallback = auto.render_rgba(&mut source)?;
    if auto.backend() != Backend::Cpu || auto.fallback_reason().is_none() {
        return Err("Auto did not enter CPU fallback".into());
    }
    let mut cpu = Renderer::new(RenderPolicy::Cpu, policy)?;
    if fallback.rgba() != cpu.render_rgba(&mut source)?.rgba() {
        return Err("CPU fallback differs from an explicit CPU renderer".into());
    }
    if auto.rebind_gpu(&resources).is_ok() || auto.backend() != Backend::Cpu {
        return Err("destroyed device was accepted for rebind".into());
    }
    let (replacement_device, replacement_queue) =
        pollster::block_on(vulkan::explicit_sync_device(&args.node))?;
    let replacement = GpuResources::new(&replacement_device, &replacement_queue);
    replacement.install_device_lost_callback();
    auto.rebind_gpu(&replacement)?;
    strict.rebind_gpu(&replacement)?;
    if auto.gpu_backend() != Some(GpuBackend::Portable)
        || auto.fallback_reason().is_some()
        || auto.render_rgba(&mut source)?.rgba() != before.rgba()
        || strict.render_rgba(&mut view)?.rgba() != selected.rgba()
    {
        return Err("fresh-device rebind did not restore unchanged owner/view output".into());
    }
    deadline.finish(&replacement_device)?;
    report.stage(
        Some(batch),
        "loss_retained",
        resources::Snapshot::capture(&args.node)?,
    )?;
    Ok(())
}
