mod common;

use common::{CHILD, Result, TIMEOUT};
use std::process::Command;
use terminal_engine::{
    PresentationSchedule, Scheduler, Session, SessionId, SessionOptions,
    automation::{Condition, Observation, RevisionGuard, Wait, conditional_action},
    rendering::{Backend, RenderPolicy, Renderer},
    wgpu_renderer::{GpuResources, wgpu},
};

pub fn spawn(scheduler: &mut Scheduler, cell_width: u32, cell_height: u32) -> Result<SessionId> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", CHILD]);
    Ok(scheduler.spawn_command(
        {
            let mut options: SessionOptions = Default::default();
            options.columns = 40;
            options.rows = 8;
            options.cell_width = cell_width;
            options.cell_height = cell_height;
            options.shell_integration = false;
            options
        },
        command,
    )?)
}

fn wait(scheduler: &mut Scheduler, id: SessionId, condition: Condition) -> Result<Observation> {
    Ok(Wait::new(scheduler, id, condition, TIMEOUT)?.run(scheduler, |_, _| Ok(()))?)
}

pub fn assert_final(observation: &Observation) {
    assert!(!observation.session.alive);
    assert!(observation.output_drained);
    assert!(
        observation
            .visible_text
            .contains("keyboard:consumer keyboard")
    );
    assert!(observation.visible_text.contains("raw:consumer raw"));
    assert!(observation.visible_text.contains("size:10 52"));
    assert!(observation.visible_text.contains("final-drain-marker"));
    assert_eq!(
        observation.intelligence.process.as_ref().unwrap().exit_code,
        7
    );
}

fn gpu(mode: &str) -> Result<Option<GpuResources>> {
    if mode == "none" {
        return Ok(None);
    }
    let backends = if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else if cfg!(target_os = "windows") {
        wgpu::Backends::DX12
    } else {
        wgpu::Backends::VULKAN
    };
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let attempt = || -> Result<GpuResources> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))?;
        if !matches!(
            adapter.get_info().device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ) {
            return Err("no hardware GPU adapter is available".into());
        }
        let (device, queue) = pollster::block_on(
            adapter.request_device(&GpuResources::recommended_device_descriptor()),
        )?;
        let resources = GpuResources::new(&device, &queue);
        resources.install_device_lost_callback();
        Ok(resources)
    };
    match attempt() {
        Ok(resources) => Ok(Some(resources)),
        Err(error) if mode == "auto" => {
            eprintln!("Gizmo consumer uses CPU: {error}");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn renderer(resources: Option<&GpuResources>) -> terminal_engine::Result<Renderer> {
    match resources {
        Some(resources) => Renderer::new_with_gpu(RenderPolicy::Gpu, Default::default(), resources),
        None => Renderer::new(RenderPolicy::Cpu, Default::default()),
    }
}

fn main() -> Result {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "none".into());
    if !matches!(mode.as_str(), "none" | "auto" | "required") {
        return Err("GPU mode must be none, auto or required".into());
    }
    let resources = gpu(&mode)?;
    // The host owns one resource pool and one renderer per independent view.
    let mut first_renderer = renderer(resources.as_ref())?;
    let mut second_renderer = renderer(resources.as_ref())?;
    if resources.is_none() {
        assert_eq!(first_renderer.backend(), Backend::Cpu);
    }
    let (cell_width, cell_height) = first_renderer.cell_size();
    let mut scheduler = Scheduler::default();
    let id = spawn(&mut scheduler, cell_width, cell_height)?;
    let mut first = scheduler.session(id).unwrap().view()?;
    let mut second = scheduler.session(id).unwrap().view()?;
    assert_ne!(first.id(), second.id());
    assert_eq!(first.source_id(), id);
    wait(
        &mut scheduler,
        id,
        Condition::VisibleText("fixture-ready".into()),
    )?;
    let untouched_revision = second.revision();
    let mut schedule = PresentationSchedule::new(id);
    let (width, height) = scheduler.present(&mut schedule, |session| {
        let frame = first_renderer.render_rgba(session)?;
        Ok(((frame.width(), frame.height()), None))
    })?;
    assert!(width > 0 && height > 0);
    assert!(!scheduler.presentation_ready(&schedule, std::time::Instant::now())?);
    first.search("fixture-ready", None)?;
    assert_eq!(second.revision(), untouched_revision);

    let guard = RevisionGuard::capture(scheduler.session(id).unwrap());
    conditional_action(&mut scheduler, id, guard, |session| {
        session.commit_text("consumer keyboard")?;
        session.keyboard(common::enter())
    })?;
    wait(
        &mut scheduler,
        id,
        Condition::VisibleText("keyboard:consumer keyboard".into()),
    )?;
    let receipt = scheduler
        .with_session(id, |session| {
            session.resize(52, 10, cell_width, cell_height)?;
            session.send_with_receipt(b"consumer raw\r")
        })
        .unwrap()
        .1?;
    let final_state = wait(
        &mut scheduler,
        id,
        Condition::All(vec![
            Condition::Exited,
            Condition::Geometry {
                columns: 52,
                rows: 10,
            },
            Condition::VisibleText("final-drain-marker".into()),
        ]),
    )?;
    assert_final(&final_state);
    assert!(scheduler.presentation_ready(&schedule, std::time::Instant::now())?);
    let delivery = scheduler.session(id).unwrap().input_delivery(receipt)?;
    assert_eq!(delivery.accepted_bytes, b"consumer raw\r".len() as u64);
    assert_eq!(delivery.delivered_bytes, delivery.accepted_bytes);
    assert_eq!(
        delivery.state,
        terminal_engine::InputDeliveryState::Delivered
    );
    assert!(
        first
            .read("screen", "plain")?
            .contains("final-drain-marker")
    );
    assert!(
        second
            .read("screen", "plain")?
            .contains("final-drain-marker")
    );
    for (renderer, view) in [
        (&mut first_renderer, &mut first),
        (&mut second_renderer, &mut second),
    ] {
        if resources.is_some() {
            // Portable output stays on the host device; pixel capture is separate.
            drop(renderer.render_portable_texture(&mut *view)?);
        }
        let image = renderer.render_rgba(view)?;
        assert!(image.width() > 0 && image.height() > 0);
        assert_eq!(
            image.rgba().len(),
            image.width() as usize * image.height() as usize * 4
        );
    }
    drop(scheduler.remove(id));
    assert!(
        second
            .read("screen", "plain")?
            .contains("final-drain-marker")
    );
    let mut replacement = Session::replay(SessionOptions::default())?;
    replacement.feed(b"new binding")?;
    first.bind(&replacement)?;
    assert_eq!(first.source_id(), replacement.id());
    assert!(first.read("screen", "plain")?.contains("new binding"));
    assert!(
        !first
            .read("screen", "plain")?
            .contains("final-drain-marker")
    );
    println!(
        "Gizmo consumer passed: owned PTY, two views, resize, drain, delivery, {:?} rendering ({TIMEOUT:?} deadline)",
        first_renderer.backend()
    );
    Ok(())
}
