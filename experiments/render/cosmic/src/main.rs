use render_common::{Result, ViewRenderer, finalist};
use render_cosmic::{CpuRenderer, GpuRenderer, ResourcePool};
use terminal_engine::View;

enum Renderer {
    Cpu(CpuRenderer),
    Gpu(GpuRenderer),
}
impl ViewRenderer for Renderer {
    fn cell_size(&self) -> (u32, u32) {
        (10, 22)
    }
    fn draw_view(&mut self, view: &mut View) -> Result<()> {
        match self {
            Self::Cpu(renderer) => renderer.draw_view(view),
            Self::Gpu(renderer) => renderer.draw_view(view),
        }
    }
    fn read(&mut self) -> Result<Vec<u8>> {
        match self {
            Self::Cpu(renderer) => renderer.read(),
            Self::Gpu(renderer) => renderer.read(),
        }
    }
}
fn main() -> Result<()> {
    let mut pool = ResourcePool::default();
    finalist(|gpu, width, height| {
        if gpu {
            Ok(Renderer::Gpu(pool.gpu(width, height)?))
        } else {
            Ok(Renderer::Cpu(pool.cpu(width, height)?))
        }
    })
}
