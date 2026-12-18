//! A small window host, not an application: one PTY, one retained GPU renderer.
mod input;
use std::{sync::Arc, time::Instant};
use terminal_engine::{
    PresentationSchedule, Scheduler, SessionId, SessionOptions,
    wgpu_renderer::{GpuRenderer, GpuResources, RenderOptions, wgpu},
};
use winit::{
    application::ApplicationHandler,
    event::{Ime, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::ModifiersState,
    window::{Window, WindowId},
};
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

struct Terminal {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: GpuRenderer,
    scheduler: Scheduler,
    schedule: PresentationSchedule,
    id: SessionId,
    modifiers: ModifiersState,
    zero_sized: bool,
    occluded: bool,
    exit: Option<i32>,
    frames: u64,
}
impl Terminal {
    fn new(
        event_loop: &ActiveEventLoop,
        proxy: EventLoopProxy<()>,
        command: &[std::ffi::OsString],
    ) -> Result<Self> {
        let window = Arc::new(
            event_loop.create_window(
                Window::default_attributes()
                    .with_title("Terminal Engine — GPU example")
                    .with_inner_size(winit::dpi::PhysicalSize::new(800, 480)),
            )?,
        );
        window.set_ime_allowed(true);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))?;
        eprintln!("adapter: {:?}", adapter.get_info());
        let (device, queue) = pollster::block_on(
            adapter.request_device(&GpuResources::recommended_device_descriptor()),
        )?;
        let resources = GpuResources::new(&device, &queue);
        resources.install_device_lost_callback();
        let mut render_options = RenderOptions::default();
        render_options.padding = 0;
        let renderer = GpuRenderer::new(&resources, render_options)?;
        let (cell_width, cell_height) = renderer.cell_size();
        window.set_resize_increments(Some(winit::dpi::PhysicalSize::new(cell_width, cell_height)));
        let size = window.inner_size();
        let columns = (size.width / cell_width).max(1);
        let rows = (size.height / cell_height).max(1);
        let config = surface
            .get_default_config(&adapter, columns * cell_width, rows * cell_height)
            .ok_or("surface has no supported configuration")?;
        surface.configure(&device, &config);
        let mut options = SessionOptions::default();
        options.columns = columns;
        options.rows = rows;
        options.cell_width = cell_width;
        options.cell_height = cell_height;
        let mut scheduler = Scheduler::default();
        let id = if let Some(program) = command.first() {
            let mut child = std::process::Command::new(program);
            child.args(&command[1..]);
            scheduler.spawn_command(options, child)?
        } else {
            scheduler.spawn(options)?
        };
        // Producers only enqueue a native event. The event-loop thread owns sessions.
        scheduler.set_waker(Some(Arc::new(move || {
            let _ = proxy.send_event(());
        })));
        Ok(Self {
            window,
            surface,
            config,
            device,
            queue,
            renderer,
            scheduler,
            schedule: PresentationSchedule::new(id),
            id,
            modifiers: ModifiersState::empty(),
            zero_sized: false,
            occluded: false,
            exit: None,
            frames: 0,
        })
    }
    fn resize(&mut self, size: winit::dpi::PhysicalSize<u32>) -> Result<()> {
        self.zero_sized = size.width == 0 || size.height == 0;
        if self.zero_sized {
            return Ok(());
        }
        let (width, height) = self.renderer.cell_size();
        let columns = (size.width / width).max(1);
        let rows = (size.height / height).max(1);
        self.scheduler
            .with_session(self.id, |session| {
                session.resize(columns, rows, width, height)
            })
            .unwrap()
            .1?;
        // Whole-cell swapchain geometry also works when a WM ignores resize increments.
        self.config.width = columns * width;
        self.config.height = rows * height;
        self.surface.configure(&self.device, &self.config);
        self.schedule.invalidate();
        self.window.request_redraw();
        Ok(())
    }
    fn can_present(&self) -> bool {
        !self.zero_sized && !self.occluded && self.window.is_minimized() != Some(true)
    }
    fn service(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        for update in self.scheduler.service() {
            if let Some(error) = update.error {
                return Err(error.into());
            }
            if !update.alive && update.output_drained {
                self.exit = Some(
                    self.scheduler
                        .session(self.id)
                        .unwrap()
                        .intelligence()
                        .process
                        .ok_or("missing process exit")?
                        .exit_code,
                );
            }
        }
        // A hidden window may never receive RedrawRequested. Present the final
        // drained screen here when possible, then finish without another wake.
        if self.exit.is_some() {
            return self.redraw(event_loop);
        }
        let can_present = self.can_present();
        if can_present
            && self
                .scheduler
                .presentation_ready(&self.schedule, Instant::now())?
        {
            self.window.request_redraw();
        }
        let deadline = if !can_present {
            self.scheduler.next_deadline()
        } else {
            self.scheduler.presentation_deadline(&self.schedule)?
        };
        event_loop.set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        Ok(())
    }
    fn redraw(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        if !self.can_present() {
            return self.finish_exit(event_loop);
        }
        let mut state = self.surface.get_current_texture();
        if matches!(state, wgpu::CurrentSurfaceTexture::Outdated) {
            self.surface.configure(&self.device, &self.config);
            self.schedule.invalidate();
            state = self.surface.get_current_texture();
        }
        let frame = match state {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Occluded => {
                self.occluded = true;
                return self.finish_exit(event_loop);
            }
            state => return Err(format!("surface acquisition failed: {state:?}").into()),
        };
        let renderer = &mut self.renderer;
        self.scheduler.present(&mut self.schedule, |session| {
            renderer.render(session)?;
            Ok(((), renderer.next_deadline()))
        })?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.renderer.encode_present(&mut encoder, &frame.texture)?;
        self.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        self.queue.present(frame);
        self.frames += 1;
        self.finish_exit(event_loop)
    }
    fn finish_exit(&self, event_loop: &ActiveEventLoop) -> Result<()> {
        if let Some(code) = self.exit {
            println!("process exit: {code}; presented {} frames", self.frames);
            println!(
                "final screen: {:?}",
                self.scheduler
                    .session(self.id)
                    .unwrap()
                    .read("screen", "plain")?
            );
            if code != 0 {
                return Err(format!("child exited with {code}").into());
            }
            event_loop.exit();
        }
        Ok(())
    }
    fn event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) -> Result<()> {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => self.resize(size)?,
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                if !occluded {
                    self.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop)?,
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::KeyboardInput { event, .. } => {
                let modifiers = self.modifiers;
                self.scheduler
                    .with_session(self.id, |session| {
                        input::keyboard(session, event, modifiers)
                    })
                    .unwrap()
                    .1?;
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                self.scheduler
                    .with_session(self.id, |session| session.set_preedit(&text))
                    .unwrap()
                    .1?;
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                self.scheduler
                    .with_session(self.id, |session| input::commit(session, text))
                    .unwrap()
                    .1?;
            }
            WindowEvent::Focused(focused) => {
                self.scheduler
                    .with_session(self.id, |session| session.focus(focused))
                    .unwrap()
                    .1?;
            }
            _ => {}
        }
        Ok(())
    }
}

struct App {
    proxy: EventLoopProxy<()>,
    command: Vec<std::ffi::OsString>,
    terminal: Option<Terminal>,
    error: Option<Box<dyn std::error::Error + Send + Sync>>,
}
impl App {
    fn finish(&mut self, event_loop: &ActiveEventLoop, result: Result<()>) {
        if let Err(error) = result {
            self.error = Some(error);
            event_loop.exit();
        }
    }
}
impl ApplicationHandler<()> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.terminal.is_some() {
            return;
        }
        match Terminal::new(event_loop, self.proxy.clone(), &self.command) {
            Ok(terminal) => self.terminal = Some(terminal),
            Err(error) => self.finish(event_loop, Err(error)),
        }
    }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let result = self
            .terminal
            .as_mut()
            .map_or(Ok(()), |terminal| terminal.event(event_loop, event));
        self.finish(event_loop, result);
    }
    fn user_event(&mut self, _: &ActiveEventLoop, _: ()) {}
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let result = self
            .terminal
            .as_mut()
            .map_or(Ok(()), |terminal| terminal.service(event_loop));
        self.finish(event_loop, result);
    }
}
fn main() -> Result<()> {
    let event_loop = EventLoop::<()>::with_user_event().build()?;
    let mut app = App {
        proxy: event_loop.create_proxy(),
        command: std::env::args_os().skip(1).collect(),
        terminal: None,
        error: None,
    };
    event_loop.run_app(&mut app)?;
    // Scheduler drop closes the owned PTY and reaps its child, including window-close.
    if let Some(error) = app.error {
        return Err(error);
    }
    Ok(())
}
