use render_common::{Result, measure};
use render_sugarloaf::SugarloafRenderer;

fn main() -> Result<()> {
    measure(|gpu| SugarloafRenderer::new(gpu, 800, 528))
}
