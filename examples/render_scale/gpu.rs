use super::{Result, ViewRenderer};
use terminal_engine::{
    View,
    wgpu_renderer::{GpuRenderer, GpuResources, Readback, RenderOptions, wgpu},
};

struct Target {
    renderer: GpuRenderer,
    readback: Readback,
}

impl ViewRenderer for Target {
    fn cell_size(&self) -> (u32, u32) {
        (10, 22)
    }
    fn draw_view(&mut self, view: &mut View) -> Result<()> {
        self.renderer.render(view)?;
        Ok(())
    }
    fn read(&mut self) -> Result<Vec<u8>> {
        let gpu = &self.renderer;
        Ok(self
            .readback
            .read(gpu.device(), gpu.queue(), gpu.native_texture())?)
    }
}

async fn hardware() -> Result<GpuResources> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        })
        .await?;
    let info = adapter.get_info();
    if info.device_type == wgpu::DeviceType::Cpu {
        return Err("hardware comparison requires a GPU adapter".into());
    }
    eprintln!("{} ({:?})", info.name, info.backend);
    let (device, queue) = adapter
        .request_device(&GpuResources::recommended_device_descriptor())
        .await?;
    Ok(GpuResources::new(&device, &queue))
}

pub(super) fn run(output: String, options: RenderOptions) -> Result<()> {
    let mut resources = None;
    super::run(true, output, move |width, height| {
        if resources.is_none() {
            resources = Some(pollster::block_on(hardware())?);
        }
        let renderer = resources.as_ref().unwrap().renderer(options.clone())?;
        let readback = Readback::new(renderer.device(), width, height)?;
        Ok(Target { renderer, readback })
    })
}
