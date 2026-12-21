//! Retained GPU rendering on an application-owned wgpu device and queue.
//!
//! Enable `render-gpu` without `render-cpu` for a GPU-only build. Rendering never
//! reads GPU memory. Use [`Readback`] explicitly when CPU pixels are required.
//! All textures, encoders and queues passed here must belong to the same device.

mod batch;
mod budget;
mod damage;
mod drawing;
mod effects;
mod images;
mod managed;
mod performance;
mod policy;
mod present;
mod readback;
mod recovery;
mod resources;
mod targets;
#[cfg(test)]
pub(crate) mod tests;

pub use crate::render_core::{
    Appearance, CellColor, CursorRenderState, CursorShape, EmojiPresentation, FrameCaptureOptions,
    ImeAttribute, ImeComposition, ImeRect, ImeStyle, ImeUnderline, RenderOptions, RenderableFrame,
    ShapingBoundary, Source, SynchronizedOutputState, Typography, background::*,
};
pub use batch::GpuBatch;
pub use budget::GpuMemoryUsage;
pub use damage::{PresentationDamageStats, PresentationReceipt, PresentationTarget};
pub use effects::PostprocessShader;
pub use managed::*;
pub use performance::PipelinePerformanceStats;
pub use policy::PresentationPolicy;
pub use present::PresentationRect;
pub use readback::Readback;
pub use resources::{DeviceLossNotifier, GpuResources};
pub use wgpu;

use crate::render_core::Scene;
use crate::{Error, ErrorKind, Result};
use glyphon::{Resolution, TextRenderer, Viewport};
use resources::{FORMAT, TextGroup, Vertex, texture};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use targets::TARGET_USAGE;

/// Where application graphics enter a composed frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositionStage {
    Below,
    Above,
}

pub type Compose<'a> = dyn FnMut(CompositionStage, &wgpu::Texture, &mut wgpu::CommandEncoder) + 'a;

fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}
pub(crate) fn gpu_error(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    let mut kind = ErrorKind::Native;
    while let Some(source) = cause {
        if source.is::<wgpu::RequestAdapterError>() {
            kind = ErrorKind::Unsupported;
            break;
        }
        if source.is::<glyphon::PrepareError>() {
            kind = ErrorKind::LimitExceeded;
            break;
        }
        if source.is::<glyphon::RenderError>() {
            kind = ErrorKind::State;
            break;
        }
        if let Some(error) = source.downcast_ref::<wgpu::PollError>() {
            kind = match error {
                wgpu::PollError::Timeout => ErrorKind::Timeout,
                wgpu::PollError::WrongSubmissionIndex(..) => ErrorKind::InvalidInput,
                wgpu::PollError::CantWait => ErrorKind::Unsupported,
            };
            break;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(error) = source.downcast_ref::<wgpu::hal::DeviceError>() {
            kind = match error {
                wgpu::hal::DeviceError::Lost => ErrorKind::DeviceLost,
                wgpu::hal::DeviceError::OutOfMemory => ErrorKind::OutOfMemory,
                _ => ErrorKind::Native,
            };
            break;
        }
        if let Some(error) = source.downcast_ref::<wgpu::Error>() {
            kind = match error {
                wgpu::Error::OutOfMemory { .. } => ErrorKind::OutOfMemory,
                wgpu::Error::Validation { .. } => ErrorKind::InvalidInput,
                _ => ErrorKind::Native,
            };
            if kind != ErrorKind::Native {
                break;
            }
        }
        cause = source.source();
    }
    Error::with_source(kind, error)
}

/// A retained terminal texture and per-terminal rendering state.
///
/// Clone [`GpuResources`] to share device pipelines and glyph caches across
/// renderers. Geometry follows the source and [`RenderOptions`], not the session's
/// image-cell metadata. No window, adapter, device, or queue is created here.
pub struct GpuRenderer {
    resources: GpuResources,
    text_group: Rc<RefCell<TextGroup>>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    paint_texture: wgpu::Texture,
    paint_binding: wgpu::BindGroup,
    view: wgpu::TextureView,
    presentation_bindings: RefCell<
        HashMap<(wgpu::TextureFormat, present::PresentationKind), present::PresentationBinding>,
    >,
    external_target: bool,
    images: images::Images,
    effects: effects::EffectsState,
    pub(crate) scene: Scene,
    viewport: Viewport,
    text_renderer: TextRenderer,
    vertices: Vec<Vertex>,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: u64,
    clear_target: bool,
    previous_output: Option<wgpu::Texture>,
    previous_output_external: bool,
    presentation_damage: damage::DamageState,
    performance: Rc<performance::Performance>,
    text_epoch: u64,
}

impl GpuRenderer {
    pub fn new(resources: &GpuResources, options: RenderOptions) -> Result<Self> {
        Self::new_with_fonts(resources, options, None)
    }

    pub(super) fn new_with_fonts(
        resources: &GpuResources,
        options: RenderOptions,
        fonts: Option<Vec<std::sync::Arc<Vec<u8>>>>,
    ) -> Result<Self> {
        if let Some(error) = resources.device_loss() {
            return Err(error);
        }
        let (width, height) = options.dimensions(1, 1)?;
        let mut shared = resources.0.borrow_mut();
        Self::check_dimensions(&shared.device, width, height)?;
        let text_group = match fonts {
            Some(fonts) => shared.text_group_with_fonts(&options, fonts)?,
            None => shared.text_group(&options)?,
        };
        let mut group = text_group.borrow_mut();
        let text = group.text.clone();
        let target = texture(
            &shared.device,
            width,
            height,
            "terminal output",
            TARGET_USAGE,
        );
        let (paint_texture, view, paint_binding) = Self::paint_target(
            &shared.device,
            &target,
            false,
            options.appearance.background_alpha(),
            &shared.resolve,
        );
        // Image layers are allocated only when the scene actually contains them.
        let mut viewport = Viewport::new(&shared.device, &shared.cache);
        viewport.update(&shared.queue, Resolution { width, height });
        let text_renderer = TextRenderer::new(
            &mut group.atlas,
            &shared.device,
            wgpu::MultisampleState::default(),
            None,
        );
        let vertex_capacity = 256;
        let vertex_buffer = Self::vertex_buffer(&shared.device, vertex_capacity);
        drop(group);
        let images = images::Images::new(&shared.device, &shared.native_images);
        let performance = images.performance.clone();
        Ok(Self {
            resources: resources.clone(),
            text_group,
            device: shared.device.clone(),
            queue: shared.queue.clone(),
            texture: target,
            paint_texture,
            paint_binding,
            view,
            presentation_bindings: RefCell::new(HashMap::new()),
            external_target: false,
            images,
            effects: Default::default(),
            scene: Scene::new(text, options),
            viewport,
            text_renderer,
            vertices: Vec::new(),
            vertex_buffer,
            vertex_capacity,
            clear_target: true,
            previous_output: None,
            previous_output_external: false,
            presentation_damage: damage::DamageState::default(),
            text_epoch: 0,
            performance,
        })
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    pub fn native_texture(&self) -> &wgpu::Texture {
        &self.texture
    }
    pub fn texture_format(&self) -> wgpu::TextureFormat {
        FORMAT
    }
    pub fn options(&self) -> &RenderOptions {
        &self.scene.options
    }
    /// Resolved background RGB for filling margins around the retained terminal grid.
    pub fn background_color(&self) -> u32 {
        self.scene.background
    }
    pub fn cell_size(&self) -> (u32, u32) {
        (
            self.scene.options.cell_width,
            self.scene.options.cell_height,
        )
    }

    /// The resource pool's reported device loss, if tracking is enabled.
    pub fn device_loss(&self) -> Option<Error> {
        self.resources.device_loss()
    }

    /// Force the next update to repaint every row and padding pixel.
    ///
    /// Call this after abandoning an encoder returned by [`Self::encode`], or
    /// after another producer modifies the output texture.
    pub fn invalidate(&mut self) {
        self.scene.invalidate();
        self.previous_output = None;
        self.clear_target = true;
    }

    /// Earliest host wake-up for a blinking cursor or synchronized output release.
    pub fn next_deadline(&self) -> Option<web_time::Instant> {
        self.scene.next_deadline()
    }

    pub fn synchronized_output(&self) -> SynchronizedOutputState {
        self.scene.sync.state()
    }

    /// Update and submit terminal commands without a GPU wait or readback.
    /// The index is absent if submission did not start or the backend cannot provide one.
    pub fn render<'a>(
        &mut self,
        source: impl Into<Source<'a>>,
    ) -> Result<Option<wgpu::SubmissionIndex>> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("terminal render"),
            });
        self.encode(source, &mut encoder)?;
        Ok(self.queue.submit([encoder.finish()]))
    }

    /// Encode an update into the caller's command encoder.
    ///
    /// Submit the encoder on this renderer's queue before encoding another update
    /// using the same resource pool. Glyph uploads and vertex uploads use that
    /// queue immediately. The atlas remains pinned until the next update; do not
    /// defer submission across updates. Call [`Self::invalidate`] if you discard
    /// these commands. Submitted GPU commands need not finish before the next call.
    pub fn encode<'a>(
        &mut self,
        source: impl Into<Source<'a>>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        self.encode_with(source.into(), encoder, None)
    }

    /// Encode an update with application graphics between the terminal's layers.
    ///
    /// `compose` runs after the background clear and again after the last terminal
    /// layer, before postprocessing. It draws into the given texture through an
    /// `Rgba8UnormSrgb` view with `LoadOp::Load`; contents are linear-premultiplied.
    /// It may submit the encoder and replace it, so that commands from another
    /// encoder run in between. Every row is redrawn on each call.
    pub fn encode_composed<'a>(
        &mut self,
        source: impl Into<Source<'a>>,
        encoder: &mut wgpu::CommandEncoder,
        compose: &mut Compose<'_>,
    ) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        self.encode_with(source.into(), encoder, Some(compose))
    }

    fn encode_with(
        &mut self,
        source: Source<'_>,
        encoder: &mut wgpu::CommandEncoder,
        compose: Option<&mut Compose<'_>>,
    ) -> Result<()> {
        self.resources.ensure_unbatched()?;
        let result = self.encode_inner(source, encoder, compose);
        let result = result.and_then(|()| match self.device_loss() {
            Some(error) => Err(error),
            None => Ok(()),
        });
        if result.is_err() {
            self.invalidate();
        }
        result
    }
}
