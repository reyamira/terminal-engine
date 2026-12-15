use render_common::{Result, finalist};
use render_sugarloaf::SharedResources;

fn main() -> Result<()> {
    let mut resources = None;
    finalist(move |gpu, width, height| {
        if resources.is_none() {
            resources = Some(SharedResources::new()?);
        }
        resources.as_ref().unwrap().renderer(gpu, width, height)
    })
}
