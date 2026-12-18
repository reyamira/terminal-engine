use super::{Backend, RenderSource, Renderer, RgbaImage, native_error};
use crate::Result;

impl Renderer {
    pub(super) fn initialize_gpu(&mut self) -> Result<()> {
        let font = &self.options.gpu_font;
        let mut gpu =
            crate::NativeGpuRenderer::new(&font.family, font.points).map_err(native_error)?;
        gpu.set_font(font).map_err(native_error)?;
        gpu.set_appearance(&self.options.gpu_appearance)
            .map_err(native_error)?;
        self.gpu = Some(gpu);
        self.backend = Backend::Gpu;
        Ok(())
    }

    pub(super) fn prepare_gpu(&mut self, source: &RenderSource<'_>) -> Result<()> {
        let id = source.id();
        if self.source.is_some_and(|previous| previous != id) {
            self.gpu
                .as_mut()
                .expect("selected GPU")
                .detach()
                .map_err(native_error)?;
        }
        self.source = Some(id);
        Ok(())
    }

    pub(super) fn gpu_failed(&self) -> bool {
        self.gpu.as_ref().is_some_and(|gpu| {
            gpu.is_poisoned() || gpu.device_state().is_ok_and(|state| state.is_lost())
        })
    }
}

pub(super) fn capture(
    source: &mut RenderSource<'_>,
    gpu: &mut crate::NativeGpuRenderer,
    max_pixels: u64,
) -> Result<RgbaImage> {
    let pixels = match source {
        RenderSource::Session(session) => session.capture_gpu(gpu)?,
        RenderSource::View(view) => view.capture_gpu(gpu)?,
    };
    RgbaImage::from_gpu(pixels, max_pixels)
}
