//! Rendering policy for sessions and independent views.
//!
//! `headless` alone provides CPU pixels and PNG. `gpu-experiment` additionally
//! enables native EGL textures and GPU readback. No GPU dependency is required
//! by CPU callers. `Auto` tries GPU initialization, then uses CPU if unavailable.
//! After device loss or a poisoned renderer, only pixel outputs fall back to CPU.
//! Texture requests never substitute CPU pixels or upload a CPU screenshot.
//!
//! CPU and native GPU fonts have different metrics and rasterization. Configure
//! both options explicitly when comparing them. Rendering never resizes a session
//! or its PTY. Use [`Renderer::cell_size`] to configure session cell geometry.

#[cfg(feature = "gpu-experiment")]
mod gpu;
mod image;
mod source;
#[cfg(test)]
mod tests;

use crate::{Error, ErrorKind, Result, headless};
pub use image::RgbaImage;
pub use source::RenderSource;

/// Requested backend. `Gpu` never silently uses CPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RenderPolicy {
    #[default]
    Auto,
    Cpu,
    Gpu,
}

/// The backend currently selected by a renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Cpu,
    Gpu,
}

/// Backend-specific settings, without silently ignoring unsupported CPU options.
#[derive(Clone, Debug, Default)]
pub struct RenderOptions {
    /// CPU font files, geometry, padding, appearance, and allocation limits.
    /// These settings also apply after an automatic CPU fallback.
    /// `cpu.max_pixels` also bounds the owned GPU readback output.
    pub cpu: headless::RenderOptions,
    /// Native font discovery and DPI. GPU textures have no outer padding;
    /// their cell geometry comes from native font measurement, not `cpu`.
    #[cfg(feature = "gpu-experiment")]
    pub gpu_font: crate::GpuFontOptions,
    /// Native GPU appearance. The terminal supplies cursor shape and visibility.
    #[cfg(feature = "gpu-experiment")]
    pub gpu_appearance: crate::GpuAppearance,
}

/// A reusable, owner-thread renderer. GPU leases borrow this renderer exclusively.
/// After automatic fallback, this renderer stays on CPU; create another to retry GPU.
pub struct Renderer {
    policy: RenderPolicy,
    options: RenderOptions,
    backend: Backend,
    cpu: Option<headless::Renderer>,
    fallback_reason: Option<Error>,
    #[cfg(feature = "gpu-experiment")]
    gpu: Option<crate::GpuRenderer>,
    #[cfg(feature = "gpu-experiment")]
    source: Option<crate::SessionId>,
}

/// A native texture lease. CPU-only builds cannot construct this type.
/// With `gpu-experiment`, [`Texture::native_mut`] supports native GPU consumers.
pub struct Texture<'a> {
    #[cfg(feature = "gpu-experiment")]
    frame: crate::GpuFrame<'a>,
    _borrow: std::marker::PhantomData<&'a mut ()>,
}

#[cfg(feature = "gpu-experiment")]
impl<'a> Texture<'a> {
    /// Native texture metadata, valid only while this lease remains live.
    pub fn info(&self) -> crate::GpuFrameInfo {
        self.frame.info()
    }

    pub fn native(&self) -> &crate::GpuFrame<'a> {
        &self.frame
    }

    /// Pass this lease to a shared EGL host or DMA-BUF exporter.
    pub fn native_mut(&mut self) -> &mut crate::GpuFrame<'a> {
        &mut self.frame
    }

    pub fn into_native(self) -> crate::GpuFrame<'a> {
        self.frame
    }

    pub fn release(self) -> Result<()> {
        self.frame.release().map_err(native_error)
    }
}

impl Renderer {
    pub fn new(policy: RenderPolicy, options: RenderOptions) -> Result<Self> {
        let mut renderer = Self {
            policy,
            options,
            backend: Backend::Cpu,
            cpu: None,
            fallback_reason: None,
            #[cfg(feature = "gpu-experiment")]
            gpu: None,
            #[cfg(feature = "gpu-experiment")]
            source: None,
        };
        if policy != RenderPolicy::Cpu {
            match renderer.initialize_gpu() {
                Ok(()) => return Ok(renderer),
                Err(error) if policy == RenderPolicy::Auto => {
                    renderer.fallback_reason = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        renderer.initialize_cpu()?;
        Ok(renderer)
    }

    pub fn policy(&self) -> RenderPolicy {
        self.policy
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    pub fn options(&self) -> &RenderOptions {
        &self.options
    }

    /// GPU initialization or device failure that selected CPU under `Auto`.
    pub fn fallback_reason(&self) -> Option<&Error> {
        self.fallback_reason.as_ref()
    }

    /// Selected backend's physical cell dimensions. CPU may add outer padding.
    /// An automatic fallback can change these dimensions to the CPU settings.
    pub fn cell_size(&self) -> (u32, u32) {
        #[cfg(feature = "gpu-experiment")]
        if let Some(gpu) = &self.gpu {
            let metrics = gpu.metrics();
            return (metrics.width, metrics.height);
        }
        (self.options.cpu.cell_width, self.options.cpu.cell_height)
    }

    /// Render owned, top-left, straight RGBA8 sRGB pixels.
    /// `Auto` falls back only for unavailable GPU initialization or GPU failure,
    /// not terminal errors, invalid geometry, or a missing synchronized first frame.
    pub fn render_rgba<'s>(&mut self, source: impl Into<RenderSource<'s>>) -> Result<RgbaImage> {
        let mut source = source.into();
        #[cfg(feature = "gpu-experiment")]
        if self.backend == Backend::Gpu {
            let result = self.prepare_gpu(&source).and_then(|()| {
                gpu::capture(
                    &mut source,
                    self.gpu.as_mut().expect("selected GPU"),
                    self.options.cpu.max_pixels,
                )
            });
            match result {
                Ok(image) => return Ok(image),
                Err(error) if self.policy == RenderPolicy::Auto && self.gpu_failed() => {
                    self.fallback_reason = Some(error);
                    self.initialize_cpu()?;
                    self.gpu = None;
                    self.source = None;
                }
                Err(error) => return Err(error),
            }
        }
        source.render_cpu(self.cpu.as_ref().expect("selected CPU"))
    }

    /// Render and encode PNG without writing a file.
    pub fn render_png<'s>(&mut self, source: impl Into<RenderSource<'s>>) -> Result<Vec<u8>> {
        self.render_rgba(source)?.png()
    }

    /// Render a native GPU texture without readback. `None` means no new frame,
    /// including unchanged content or an active synchronized-output hold.
    /// CPU policy, CPU fallback, and CPU-only builds return `Unsupported`.
    /// GPU failures remain errors, even under `Auto`; textures cannot use CPU fallback.
    pub fn render_texture<'a, 's>(
        &'a mut self,
        source: impl Into<RenderSource<'s>>,
    ) -> Result<Option<Texture<'a>>> {
        if self.backend != Backend::Gpu {
            return Err(no_texture());
        }
        #[cfg(feature = "gpu-experiment")]
        {
            let mut source = source.into();
            self.prepare_gpu(&source)?;
            return source
                .render_gpu(self.gpu.as_mut().expect("selected GPU"))
                .map(|frame| {
                    frame.map(|frame| Texture {
                        frame,
                        _borrow: std::marker::PhantomData,
                    })
                });
        }
        #[cfg(not(feature = "gpu-experiment"))]
        {
            let _ = source;
            Err(no_texture())
        }
    }

    /// Access the selected native backend for host creation, diagnostics,
    /// deadlines, and device-loss notification. `None` means CPU is selected.
    #[cfg(feature = "gpu-experiment")]
    pub fn gpu(&self) -> Option<&crate::GpuRenderer> {
        self.gpu.as_ref()
    }

    /// Direct native changes affect subsequent renders. Do not close or detach
    /// this renderer manually; create a new policy renderer to change backends.
    #[cfg(feature = "gpu-experiment")]
    pub fn gpu_mut(&mut self) -> Option<&mut crate::GpuRenderer> {
        self.gpu.as_mut()
    }

    fn initialize_cpu(&mut self) -> Result<()> {
        if self.cpu.is_none() {
            self.cpu = Some(headless::Renderer::new(self.options.cpu.clone()).map_err(
                |error| match &self.fallback_reason {
                    Some(gpu) => Error::new(
                        error.kind(),
                        format!("CPU fallback failed: {error}; GPU: {gpu}"),
                    ),
                    None => error,
                },
            )?);
        }
        self.backend = Backend::Cpu;
        Ok(())
    }

    #[cfg(not(feature = "gpu-experiment"))]
    fn initialize_gpu(&mut self) -> Result<()> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "GPU rendering requires the gpu-experiment feature",
        ))
    }
}

fn no_texture() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "native textures require the selected GPU backend and gpu-experiment feature",
    )
}

#[cfg(feature = "gpu-experiment")]
fn native_error(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Native, message)
}
