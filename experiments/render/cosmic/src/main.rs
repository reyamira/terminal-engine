use render_common::{Renderer, Result, run};
use render_cosmic::{CpuRenderer, GpuRenderer};

fn main() -> Result<()> {
    run(
        |gpu: bool, width: u32, height: u32| -> Result<Box<dyn Renderer>> {
            if gpu {
                Ok(Box::new(GpuRenderer::new(width, height)?))
            } else {
                Ok(Box::new(CpuRenderer::new(width, height)?))
            }
        },
    )
}
