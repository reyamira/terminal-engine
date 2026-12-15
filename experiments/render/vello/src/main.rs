use render_common::{Renderer, Result, run};
use render_vello::{CpuRenderer, GpuRenderer};

fn main() -> Result<()> {
    run(|gpu, width, height| -> Result<Box<dyn Renderer>> {
        if gpu {
            Ok(Box::new(GpuRenderer::new(width, height)?))
        } else {
            Ok(Box::new(CpuRenderer::new(width, height)?))
        }
    })
}
