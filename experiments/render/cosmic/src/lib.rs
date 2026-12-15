mod cpu;
mod gpu;
mod resources;
mod scene;
mod shaping;

pub use cpu::CpuRenderer;
pub use gpu::GpuRenderer;

/// Reuses fonts, shaped runs, glyph pixels, GPU device, atlas and pipelines.
#[derive(Default)]
pub struct ResourcePool {
    text: Option<scene::SharedText>,
    gpu: Option<resources::SharedGpu>,
}
impl ResourcePool {
    fn text(&mut self) -> scene::SharedText {
        self.text.get_or_insert_with(Default::default).clone()
    }
    pub fn cpu(&mut self, width: u32, height: u32) -> render_common::Result<CpuRenderer> {
        CpuRenderer::with_resources(width, height, self.text())
    }
    pub fn gpu(&mut self, width: u32, height: u32) -> render_common::Result<GpuRenderer> {
        if self.gpu.is_none() {
            self.gpu = Some(std::rc::Rc::new(std::cell::RefCell::new(
                resources::GpuResources::new()?,
            )));
        }
        GpuRenderer::with_resources(
            width,
            height,
            self.text(),
            self.gpu.as_ref().unwrap().clone(),
        )
    }
}
