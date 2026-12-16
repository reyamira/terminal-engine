use super::{Backend, Error, ErrorKind, RenderPolicy, RenderSource, Renderer, Result, RgbaImage};
use crate::wgpu_renderer::{self, GpuResources, Readback, wgpu};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};

/// A borrowed, renderer-owned portable texture on the caller's device.
///
/// Rendering has already been submitted on the caller's queue. Sample or copy
/// `texture()` directly, or encode presentation into a same-size surface texture.
/// This lease prevents another policy render until the borrow ends. It performs
/// no readback, GPU wait, or CPU screenshot upload.
pub struct PortableTexture<'a> {
    renderer: &'a wgpu_renderer::GpuRenderer,
}

impl PortableTexture<'_> {
    pub fn texture(&self) -> &wgpu::Texture {
        self.renderer.native_texture()
    }

    /// Encode presentation without submitting. Use this device and queue, and a
    /// same-size RGBA/BGRA Unorm or sRGB target with RENDER_ATTACHMENT usage.
    pub fn encode_present(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
    ) -> Result<()> {
        self.renderer.encode_present(encoder, target)
    }
}

pub(super) struct State {
    pub renderer: wgpu_renderer::GpuRenderer,
    readback: Option<(u32, u32, Readback)>,
    capture: RefCell<Option<(u64, Arc<Vec<u8>>)>>,
    capture_allowed: Cell<bool>,
}

impl State {
    fn new(resources: &GpuResources, options: crate::headless::RenderOptions) -> Result<Self> {
        let mut renderer = resources.renderer(options)?;
        renderer.invalidate();
        Ok(Self {
            renderer,
            readback: None,
            capture: RefCell::new(None),
            capture_allowed: Cell::new(true),
        })
    }

    pub fn failed(&self) -> bool {
        self.renderer.device_loss().is_some()
    }

    fn render(&mut self, source: &mut RenderSource<'_>) -> Result<()> {
        // Poll once without waiting to dispatch the backend's loss notification.
        let poll = self.renderer.device().poll(wgpu::PollType::Poll);
        if let Some(error) = self.renderer.device_loss() {
            return Err(error);
        }
        poll.map_err(|error| Error::new(ErrorKind::Native, error.to_string()))?;
        self.renderer.render(source.portable())?;
        if let Some(error) = self.renderer.device_loss() {
            return Err(error);
        }
        Ok(())
    }

    fn expose_texture(&self) {
        // Escaped texture handles permit external queue writes that our damage
        // revision cannot track. Keep explicit capture fresh from then on.
        self.capture_allowed.set(false);
        self.capture.borrow_mut().take();
    }

    pub fn capture(&mut self, source: &mut RenderSource<'_>) -> Result<RgbaImage> {
        self.render(source)?;
        let texture = self.renderer.native_texture();
        let (width, height) = (texture.width(), texture.height());
        let revision = self.renderer.output_revision();
        if let Some((cached_revision, data)) = self.capture.borrow().as_ref()
            && *cached_revision == revision
        {
            return Ok(RgbaImage::from_portable(width, height, data.clone()));
        }
        self.capture.get_mut().take();
        if !self
            .readback
            .as_ref()
            .is_some_and(|(w, h, _)| (*w, *h) == (width, height))
        {
            self.readback = Some((
                width,
                height,
                Readback::new(self.renderer.device(), width, height)?,
            ));
        }
        let mut data = self
            .readback
            .as_mut()
            .expect("initialized readback")
            .2
            .read(self.renderer.device(), self.renderer.queue(), texture)?;
        if let Some(error) = self.renderer.device_loss() {
            return Err(error);
        }
        crate::render_core::straight_alpha(&mut data);
        let data = Arc::new(data);
        if self.capture_allowed.get() {
            *self.capture.borrow_mut() = Some((revision, data.clone()));
        }
        Ok(RgbaImage::from_portable(width, height, data))
    }
}

impl Renderer {
    /// Bind fresh portable resources and fully invalidate retained rendering state.
    ///
    /// Use this to recover after loss, or to replace a native/portable device.
    /// No adapter, device, or queue is created. A failed bind preserves the previous
    /// backend and fallback reason. CPU policy rejects rebinding with `Unsupported`.
    pub fn rebind_gpu(&mut self, resources: &GpuResources) -> Result<()> {
        if self.policy == RenderPolicy::Cpu {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "CPU render policy cannot bind a GPU",
            ));
        }
        let portable = State::new(resources, self.options.cpu.clone())?;
        #[cfg(feature = "native-offscreen")]
        {
            self.gpu = None;
            self.source = None;
        }
        self.portable = Some(portable);
        self.cpu = None;
        self.backend = Backend::Gpu;
        self.fallback_reason = None;
        Ok(())
    }

    /// Render a portable texture without readback. Unlike native EGL leases,
    /// unchanged content still returns the current retained texture.
    /// CPU/native selection returns `Unsupported`. Loss returns `Native`, even
    /// under `Auto`; only `render_rgba` and `render_png` can fall back to CPU.
    pub fn render_portable_texture<'a, 's>(
        &'a mut self,
        source: impl Into<RenderSource<'s>>,
    ) -> Result<PortableTexture<'a>> {
        let portable = self.portable.as_mut().ok_or_else(|| Error::new(
            ErrorKind::Unsupported,
            "portable texture output requires supplied render-gpu resources and the selected portable GPU backend",
        ))?;
        portable.render(&mut source.into())?;
        portable.expose_texture();
        Ok(PortableTexture {
            renderer: &portable.renderer,
        })
    }

    /// Access the selected portable backend. `None` means CPU or native EGL.
    pub fn portable_gpu(&self) -> Option<&wgpu_renderer::GpuRenderer> {
        self.portable.as_ref().map(|portable| {
            portable.expose_texture();
            &portable.renderer
        })
    }
}
