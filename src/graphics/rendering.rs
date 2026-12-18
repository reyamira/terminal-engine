//! Rendering policy for sessions and independent views.
//!
//! `render-cpu` provides CPU pixels and PNG. With `render-gpu`, caller-supplied
//! wgpu resources take priority over native EGL (`native-offscreen`).
//! Without supplied resources, `Auto` retains native GPU/CPU selection.
//! After device loss, only pixel outputs fall back to CPU. Texture requests
//! never substitute CPU pixels or upload a CPU screenshot.
//!
//! CPU and native GPU fonts have different metrics and rasterization. Configure
//! both options explicitly when comparing them. Rendering never resizes a session
//! or its PTY. Use [`Renderer::cell_size`] to configure session cell geometry.

#[cfg(feature = "native-offscreen")]
mod gpu;
mod image;
#[cfg(feature = "render-gpu")]
mod portable;
mod source;
#[cfg(test)]
mod tests;

use crate::{Error, ErrorKind, Result, headless};
pub use image::RgbaImage;
#[cfg(feature = "render-gpu")]
pub use portable::PortableTexture;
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

/// The selected GPU implementation, if [`Renderer::backend`] is [`Backend::Gpu`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GpuBackend {
    Native,
    Portable,
}

/// The GPU operation that caused automatic CPU fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FallbackStage {
    Initialization,
    DeviceFailure,
}

/// Structured context for an automatic GPU-to-CPU fallback.
/// The diagnostic remains available until a successful GPU rebind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FallbackDiagnostic {
    pub gpu_backend: GpuBackend,
    pub stage: FallbackStage,
    pub error: Error,
}

/// Backend-specific settings, without silently ignoring unsupported CPU options.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct RenderOptions {
    /// CPU and portable GPU fonts, geometry, padding, appearance, and limits.
    /// These settings also apply after an automatic CPU fallback.
    /// `cpu.max_pixels` also bounds native GPU readback output.
    pub cpu: headless::RenderOptions,
    /// Native font discovery and DPI. GPU textures have no outer padding;
    /// their cell geometry comes from native font measurement, not `cpu`.
    #[cfg(feature = "native-offscreen")]
    pub gpu_font: crate::GpuFontOptions,
    /// Native GPU appearance. The terminal supplies cursor shape and visibility.
    #[cfg(feature = "native-offscreen")]
    pub gpu_appearance: crate::GpuAppearance,
}

/// A reusable, owner-thread renderer. GPU leases borrow this renderer exclusively.
/// After automatic fallback, call `rebind_gpu` with fresh portable resources to retry.
pub struct Renderer {
    policy: RenderPolicy,
    options: RenderOptions,
    backend: Backend,
    cpu: Option<headless::Target>,
    fallback: Option<FallbackDiagnostic>,
    #[cfg(feature = "render-gpu")]
    portable: Option<portable::State>,
    #[cfg(feature = "native-offscreen")]
    gpu: Option<crate::NativeGpuRenderer>,
    #[cfg(feature = "native-offscreen")]
    source: Option<crate::SessionId>,
}

/// A native texture lease. CPU-only builds cannot construct this type.
#[cfg_attr(
    feature = "native-offscreen",
    doc = "Use [`Texture::native_mut`] for native GPU access."
)]
pub struct Texture<'a> {
    #[cfg(feature = "native-offscreen")]
    frame: crate::GpuFrame<'a>,
    _borrow: std::marker::PhantomData<&'a mut ()>,
}

#[cfg(feature = "native-offscreen")]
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
        let mut renderer = Self::uninitialized(policy, options);
        let result = if policy == RenderPolicy::Cpu {
            Ok(())
        } else {
            renderer.initialize_gpu()
        };
        renderer.finish_initialization(result, GpuBackend::Native)
    }

    /// Prefer the caller's portable device over native EGL.
    /// `Cpu` ignores these resources. `Gpu` returns initialization/loss errors.
    /// Device loss must be tracked or forwarded through `GpuResources`.
    #[cfg(feature = "render-gpu")]
    pub fn new_with_gpu(
        policy: RenderPolicy,
        options: RenderOptions,
        resources: &crate::wgpu_renderer::GpuResources,
    ) -> Result<Self> {
        let mut renderer = Self::uninitialized(policy, options);
        let result = if policy == RenderPolicy::Cpu {
            Ok(())
        } else {
            renderer.rebind_gpu(resources)
        };
        renderer.finish_initialization(result, GpuBackend::Portable)
    }

    fn uninitialized(policy: RenderPolicy, options: RenderOptions) -> Self {
        Self {
            policy,
            options,
            backend: Backend::Cpu,
            cpu: None,
            fallback: None,
            #[cfg(feature = "render-gpu")]
            portable: None,
            #[cfg(feature = "native-offscreen")]
            gpu: None,
            #[cfg(feature = "native-offscreen")]
            source: None,
        }
    }

    fn finish_initialization(
        mut self,
        result: Result<()>,
        gpu_backend: GpuBackend,
    ) -> Result<Self> {
        match result {
            Ok(()) => {}
            Err(error)
                if self.policy == RenderPolicy::Auto
                    && matches!(
                        error.kind(),
                        ErrorKind::Native
                            | ErrorKind::Unsupported
                            | ErrorKind::DeviceLost
                            | ErrorKind::RecoveryRequired
                            | ErrorKind::OutOfMemory
                    ) =>
            {
                self.fallback = Some(FallbackDiagnostic {
                    gpu_backend,
                    stage: FallbackStage::Initialization,
                    error,
                });
            }
            Err(error) => return Err(error),
        }
        if self.backend == Backend::Cpu {
            self.initialize_cpu()?;
        }
        Ok(self)
    }

    pub fn policy(&self) -> RenderPolicy {
        self.policy
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    pub fn gpu_backend(&self) -> Option<GpuBackend> {
        #[cfg(feature = "render-gpu")]
        if self.portable.is_some() {
            return Some(GpuBackend::Portable);
        }
        #[cfg(feature = "native-offscreen")]
        if self.gpu.is_some() {
            return Some(GpuBackend::Native);
        }
        None
    }

    pub fn options(&self) -> &RenderOptions {
        &self.options
    }

    /// GPU initialization or device failure that selected CPU under `Auto`.
    pub fn fallback_reason(&self) -> Option<&Error> {
        self.fallback.as_ref().map(|diagnostic| &diagnostic.error)
    }

    /// Backend, stage and original error for automatic CPU fallback.
    pub fn fallback_diagnostic(&self) -> Option<&FallbackDiagnostic> {
        self.fallback.as_ref()
    }

    /// Selected backend's physical cell dimensions. CPU may add outer padding.
    /// An automatic fallback can change these dimensions to the CPU settings.
    pub fn cell_size(&self) -> (u32, u32) {
        #[cfg(feature = "render-gpu")]
        if let Some(portable) = &self.portable {
            return portable.renderer.cell_size();
        }
        #[cfg(feature = "native-offscreen")]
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
        #[cfg(feature = "render-gpu")]
        if let Some(portable) = &mut self.portable {
            match portable.capture(&mut source) {
                Ok(image) => return Ok(image),
                Err(error) if self.policy == RenderPolicy::Auto && portable.failed() => {
                    self.fallback = Some(FallbackDiagnostic {
                        gpu_backend: GpuBackend::Portable,
                        stage: FallbackStage::DeviceFailure,
                        error,
                    });
                    self.initialize_cpu()?;
                    self.portable = None;
                }
                Err(error) => return Err(error),
            }
        }
        #[cfg(feature = "native-offscreen")]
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
                    self.fallback = Some(FallbackDiagnostic {
                        gpu_backend: GpuBackend::Native,
                        stage: FallbackStage::DeviceFailure,
                        error,
                    });
                    self.initialize_cpu()?;
                    self.gpu = None;
                    self.source = None;
                }
                Err(error) => return Err(error),
            }
        }
        source.render_cpu(self.cpu.as_mut().expect("selected CPU"))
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
        if self.gpu_backend() != Some(GpuBackend::Native) {
            return Err(no_texture());
        }
        #[cfg(feature = "native-offscreen")]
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
        #[cfg(not(feature = "native-offscreen"))]
        {
            let _ = source;
            Err(no_texture())
        }
    }

    /// Access the selected native backend for host creation and diagnostics.
    /// `None` means CPU or portable GPU is selected.
    #[cfg(feature = "native-offscreen")]
    pub fn gpu(&self) -> Option<&crate::NativeGpuRenderer> {
        self.gpu.as_ref()
    }

    /// Direct native changes affect subsequent renders. Do not close or detach
    /// this renderer manually; use `rebind_gpu` or a new policy renderer instead.
    #[cfg(feature = "native-offscreen")]
    pub fn gpu_mut(&mut self) -> Option<&mut crate::NativeGpuRenderer> {
        self.gpu.as_mut()
    }

    fn initialize_cpu(&mut self) -> Result<()> {
        if self.cpu.is_none() {
            self.cpu = Some(
                headless::Renderer::new(self.options.cpu.clone())
                    .map_err(|error| match &self.fallback {
                        Some(diagnostic) => Error::new(
                            error.kind(),
                            format!("CPU fallback failed: {error}; GPU: {}", diagnostic.error),
                        ),
                        None => error,
                    })?
                    .target(),
            );
        }
        self.backend = Backend::Cpu;
        Ok(())
    }

    #[cfg(not(feature = "native-offscreen"))]
    fn initialize_gpu(&mut self) -> Result<()> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "native GPU rendering requires native-offscreen; portable GPU requires supplied render-gpu resources",
        ))
    }
}

fn no_texture() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "native texture output requires the selected native GPU backend and native-offscreen feature",
    )
}

#[cfg(feature = "native-offscreen")]
fn native_error(error: crate::GpuError) -> Error {
    error.into()
}
