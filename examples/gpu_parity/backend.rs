use super::{Args, COLUMNS, ROWS, Result};
use terminal_engine::{
    EglDevice, GpuAppearance, GpuColor, NativeGpuRenderer, Session,
    dmabuf::vulkan,
    headless::{Appearance, CellColor, RenderOptions},
    rendering::{RenderPolicy, Renderer},
    wgpu_renderer::GpuResources,
};

pub enum Backend {
    Egl {
        renderer: NativeGpuRenderer,
        device: EglDevice,
        generation: u64,
        identity: String,
    },
    Wgpu {
        renderer: Renderer,
        resources: GpuResources,
        identity: String,
    },
    Cpu(Renderer),
}

pub fn options(args: &Args, appearance: Appearance) -> RenderOptions {
    let cell = args.cell.expect("parent supplies measured metrics");
    {
        let mut options: RenderOptions = Default::default();
        options.font_family = args.family.clone();
        options.font_size = args.points * 96.0 / 72.0;
        options.cell_width = cell.0;
        options.cell_height = cell.1;
        options.baseline = args.baseline;
        options.padding = 0;
        options.appearance = appearance;
        options.typography.fallback_families = args.fallback_families.clone();
        options
    }
}

impl Backend {
    pub fn new(args: &Args, name: &str) -> Result<Self> {
        Ok(match name {
            "egl" => {
                let device = EglDevice::new(args.node.to_str().ok_or("DRM path is not UTF-8")?)?;
                // SAFETY: this thread owns the EGL host until after the renderer closes.
                let renderer = unsafe {
                    NativeGpuRenderer::from_egl(&args.family, args.points, device.handles())?
                };
                let identity = renderer.graphics_info()?.to_string();
                if ["llvmpipe", "softpipe", "swrast"]
                    .iter()
                    .any(|name| identity.to_lowercase().contains(name))
                {
                    return Err("EGL reference must use real GPU hardware".into());
                }
                Self::Egl {
                    renderer,
                    device,
                    generation: 0,
                    identity,
                }
            }
            "wgpu" => pollster::block_on(async {
                let adapter = vulkan::adapter(&args.node).await?;
                let info = adapter.get_info();
                let identity = format!(
                    "{} {:?} vendor={:#x} device={:#x} driver={} {}",
                    info.name,
                    info.backend,
                    info.vendor,
                    info.device,
                    info.driver,
                    info.driver_info
                );
                let (device, queue) = adapter
                    .request_device(&GpuResources::recommended_device_descriptor())
                    .await?;
                let resources = GpuResources::new(&device, &queue);
                let renderer = Renderer::new_with_gpu(
                    RenderPolicy::Gpu,
                    {
                        let mut configured: terminal_engine::rendering::RenderOptions =
                            Default::default();
                        configured.cpu = options(args, Appearance::default());
                        configured
                    },
                    &resources,
                )?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(Self::Wgpu {
                    renderer,
                    resources,
                    identity,
                })
            })?,
            "cpu" => Self::Cpu(Renderer::new(RenderPolicy::Cpu, {
                let mut configured: terminal_engine::rendering::RenderOptions = Default::default();
                configured.cpu = options(args, Appearance::default());
                configured
            })?),
            _ => return Err("unknown backend".into()),
        })
    }

    pub fn metrics(&self, args: &Args) -> Result<((u32, u32), f32)> {
        Ok(match self {
            Self::Egl { renderer, .. } => {
                let m = renderer.metrics();
                ((m.width, m.height), renderer.baseline()? as f32)
            }
            _ => (args.cell.ok_or("missing EGL cell size")?, args.baseline),
        })
    }

    pub fn identity(&self) -> &str {
        match self {
            Self::Egl { identity, .. } | Self::Wgpu { identity, .. } => identity,
            Self::Cpu(_) => "tiny-skia / cosmic-text",
        }
    }

    pub fn configure(&mut self, args: &Args, appearance: Appearance) -> Result<()> {
        let render = {
            let mut configured: terminal_engine::rendering::RenderOptions = Default::default();
            configured.cpu = options(args, appearance);
            configured
        };
        match self {
            Self::Egl { renderer, .. } => {
                let color = |value| match value {
                    CellColor::Rgb(r, g, b) => GpuColor::Rgb(r, g, b),
                    CellColor::CellForeground => GpuColor::CellForeground,
                    CellColor::CellBackground => GpuColor::CellBackground,
                };
                renderer.set_appearance(&GpuAppearance {
                    background_opacity: appearance.background_opacity,
                    background_opacity_cells: appearance.background_opacity_cells,
                    cursor_opacity: appearance.cursor_opacity,
                    minimum_contrast: appearance.minimum_contrast,
                    selection_foreground: appearance.selection_foreground.map(color),
                    selection_background: appearance.selection_background.map(color),
                    search_foreground: appearance.search_foreground.map(color),
                    search_background: appearance.search_background.map(color),
                    search_selected_foreground: appearance.search_selected_foreground.map(color),
                    search_selected_background: appearance.search_selected_background.map(color),
                })?;
            }
            Self::Wgpu {
                renderer,
                resources,
                ..
            } => *renderer = Renderer::new_with_gpu(RenderPolicy::Gpu, render, resources)?,
            Self::Cpu(renderer) => *renderer = Renderer::new(RenderPolicy::Cpu, render)?,
        }
        Ok(())
    }

    pub fn capture(&mut self, session: &mut Session, cell: (u32, u32)) -> Result<Vec<u8>> {
        match self {
            Self::Egl {
                renderer,
                generation,
                ..
            } => {
                if let Some(frame) = session.render_gpu(renderer)? {
                    let next = frame.info().generation;
                    if next <= *generation {
                        return Err("EGL leased a stale generation".into());
                    }
                    *generation = next;
                    frame.release()?;
                }
                let pixels = renderer.readback()?;
                if (pixels.width, pixels.height) != (COLUMNS * cell.0, ROWS * cell.1) {
                    return Err("EGL dimensions changed".into());
                }
                let mut output = Vec::with_capacity(pixels.data.len());
                for row in pixels.data.chunks_exact(pixels.width as usize * 4).rev() {
                    for pixel in row.chunks_exact(4) {
                        // GL encodes premultiplied linear RGB in its sRGB target.
                        // Remove alpha in linear space, not from encoded bytes.
                        let alpha = f32::from(pixel[3]) / 255.0;
                        for &channel in &pixel[..3] {
                            output.push(if alpha == 0.0 {
                                0
                            } else {
                                fast_srgb8::f32_to_srgb8(fast_srgb8::srgb8_to_f32(channel) / alpha)
                            });
                        }
                        output.push(pixel[3]);
                    }
                }
                Ok(output)
            }
            Self::Wgpu { renderer, .. } | Self::Cpu(renderer) => {
                let image = renderer.render_rgba(session)?;
                if (image.width(), image.height()) != (COLUMNS * cell.0, ROWS * cell.1) {
                    return Err("portable dimensions changed".into());
                }
                Ok(image.rgba().to_vec())
            }
        }
    }

    pub fn native_ime_rect(&mut self, session: &mut Session) -> Result<Option<[u32; 4]>> {
        match self {
            Self::Egl { renderer, .. } => Ok(session
                .gpu_ime_rect(renderer)?
                .map(|rect| [rect.x, rect.y, rect.width, rect.height])),
            _ => Ok(None),
        }
    }

    pub fn detach(&mut self) -> Result<()> {
        if let Self::Egl { renderer, .. } = self {
            renderer.detach()?;
        }
        Ok(())
    }

    pub fn recover(&mut self) -> Result<bool> {
        if let Self::Egl {
            renderer,
            generation,
            ..
        } = self
        {
            renderer.invalidate()?;
            if renderer.readback().is_ok() {
                return Err("poisoned EGL renderer accepted readback".into());
            }
            renderer.recover()?;
            *generation = 0;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn exercise_scale_changes(&mut self, session: &mut Session) -> Result<bool> {
        let Self::Egl { renderer, .. } = self else {
            return Ok(false);
        };
        let original = renderer.font_options().clone();
        for dpi in [144, 192] {
            let mut scaled = original.clone();
            scaled.dpi_x = dpi;
            scaled.dpi_y = dpi;
            let metrics = session.set_gpu_font(renderer, &scaled)?;
            let frame = session
                .render_gpu(renderer)?
                .ok_or("DPI change did not repaint")?;
            frame.release()?;
            let pixels = renderer.readback()?;
            let dimensions = (pixels.width, pixels.height);
            if dimensions != (COLUMNS * metrics.width, ROWS * metrics.height) {
                return Err("DPI change produced stale texture dimensions".into());
            }
            let rect = session
                .gpu_ime_rect(renderer)?
                .ok_or("scaled IME lost its anchor")?;
            if rect.x >= dimensions.0
                || rect.y >= dimensions.1
                || rect.width != metrics.width
                || rect.height != metrics.height
            {
                return Err("scaled native IME anchor is outside its physical cell".into());
            }
        }
        session.set_gpu_font(renderer, &original)?;
        Ok(true)
    }

    pub fn close(&mut self) -> Result<()> {
        if let Self::Egl {
            renderer, device, ..
        } = self
        {
            let stats = renderer.stats()?;
            if stats.failures != 0 || stats.leases != stats.releases {
                return Err(format!("EGL lease failure: {stats:?}").into());
            }
            renderer.close()?;
            device.close()?;
        }
        Ok(())
    }
}
