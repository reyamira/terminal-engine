use render_common::{Result, ViewRenderer, measure};
use terminal_engine::{
    GpuAppearance, GpuColor, GpuHost, GpuRenderer, View,
    headless::{RenderOptions, Renderer, Screenshot},
};

enum Control {
    Ghostty {
        host: GpuHost,
        renderer: GpuRenderer,
    },
    Resvg {
        renderer: Renderer,
        image: Option<Screenshot>,
    },
}

impl Control {
    fn new(gpu: bool) -> Result<Self> {
        let family = "DejaVu Sans Mono";
        if gpu {
            let mut renderer = GpuRenderer::new(family, 12.)?;
            renderer.set_appearance(&GpuAppearance {
                selection_foreground: Some(GpuColor::Rgb(244, 247, 255)),
                selection_background: Some(GpuColor::Rgb(54, 79, 115)),
                ..Default::default()
            })?;
            let host = renderer.create_host()?;
            Ok(Self::Ghostty { host, renderer })
        } else {
            Ok(Self::Resvg {
                renderer: Renderer::new(RenderOptions {
                    font_family: family.into(),
                    padding: 0,
                    ..Default::default()
                })?,
                image: None,
            })
        }
    }
}
impl ViewRenderer for Control {
    fn cell_size(&self) -> (u32, u32) {
        match self {
            Self::Ghostty { renderer, .. } => {
                let m = renderer.metrics();
                (m.width, m.height)
            }
            Self::Resvg { renderer, .. } => (
                renderer.options().cell_width,
                renderer.options().cell_height,
            ),
        }
    }
    fn draw_view(&mut self, view: &mut View) -> Result<()> {
        match self {
            Self::Ghostty { renderer, host } => {
                if let Some(mut texture) = view.render_gpu(renderer)? {
                    host.present(&mut texture)?;
                    texture.release()?;
                }
            }
            Self::Resvg { renderer, image } => {
                *image = Some(renderer.render_view(view)?);
            }
        }
        Ok(())
    }
    fn read(&mut self) -> Result<Vec<u8>> {
        match self {
            Self::Ghostty { host, .. } => {
                // The control uses an opaque theme. GL rows start at the bottom.
                let pixels = host.readback()?;
                let mut data = Vec::with_capacity(pixels.data.len());
                for row in pixels.data.chunks_exact(pixels.width as usize * 4).rev() {
                    data.extend_from_slice(row);
                }
                Ok(data)
            }
            Self::Resvg { image, .. } => Ok(image
                .as_ref()
                .ok_or("draw before readback")?
                .rgba()
                .to_vec()),
        }
    }
}
fn main() -> Result<()> {
    measure(Control::new)
}
