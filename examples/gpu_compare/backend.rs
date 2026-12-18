use super::{Args, COLUMNS, ROWS, Result};
use terminal_engine::{
    EglDevice, NativeGpuRenderer as EglRenderer, Session,
    dmabuf::vulkan,
    wgpu_renderer::{GpuRenderer, GpuResources, Readback, RenderOptions},
};

pub(super) enum Backend {
    Egl {
        renderer: EglRenderer,
        device: EglDevice,
        generation: u64,
        identity: String,
    },
    Wgpu {
        renderer: GpuRenderer,
        readback: Readback,
        cell: (u32, u32),
        identity: String,
    },
}

impl Backend {
    pub(super) fn new(args: &Args, name: &str) -> Result<Self> {
        match name {
            "egl" => {
                let device = EglDevice::new(args.node.to_str().ok_or("DRM path is not UTF-8")?)?;
                // SAFETY: device stays on this thread and outlives renderer.
                let renderer =
                    unsafe { EglRenderer::from_egl(&args.family, args.points, device.handles())? };
                let identity = renderer.graphics_info()?.to_string();
                if identity.to_ascii_lowercase().contains("llvmpipe")
                    || identity.to_ascii_lowercase().contains("softpipe")
                {
                    return Err("EGL software renderer is not a hardware comparison".into());
                }
                Ok(Self::Egl {
                    renderer,
                    device,
                    generation: 0,
                    identity,
                })
            }
            "wgpu" => pollster::block_on(async {
                let cell = args.cell.ok_or("WGPU child requires EGL --cell")?;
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
                let renderer = resources.renderer({
                    let mut options: RenderOptions = Default::default();
                    options.font_family = args.family.clone();
                    options.font_size = args.points * 96.0 / 72.0;
                    options.cell_width = cell.0;
                    options.cell_height = cell.1;
                    options.baseline = args.baseline;
                    options.padding = 0;
                    options.show_cursor = false;
                    options
                })?;
                let readback = Readback::new(&device, COLUMNS * cell.0, ROWS * cell.1)?;
                Ok(Self::Wgpu {
                    renderer,
                    readback,
                    cell,
                    identity,
                })
            }),
            _ => Err("unknown backend".into()),
        }
    }
    pub(super) fn cell(&self) -> (u32, u32) {
        match self {
            Self::Egl { renderer, .. } => {
                let m = renderer.metrics();
                (m.width, m.height)
            }
            Self::Wgpu { cell, .. } => *cell,
        }
    }
    pub(super) fn baseline(&self) -> Result<f32> {
        match self {
            Self::Egl { renderer, .. } => Ok(renderer.baseline()? as f32),
            Self::Wgpu { renderer, .. } => Ok(renderer.options().baseline),
        }
    }
    pub(super) fn identity(&self) -> &str {
        match self {
            Self::Egl { identity, .. } | Self::Wgpu { identity, .. } => identity,
        }
    }
    pub(super) fn frame(&mut self, session: &mut Session, rgba: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Egl {
                renderer,
                generation,
                ..
            } => {
                let frame = session
                    .render_gpu(renderer)?
                    .ok_or("EGL dropped an expected changed frame")?;
                let current = frame.info().generation;
                if current <= *generation {
                    return Err("EGL frame generation did not advance".into());
                }
                *generation = current;
                frame.release()?;
                // Native readback is bottom-left RGBA8 sRGB, premultiplied.
                // The fixture is opaque, so no unpremultiplication is needed.
                let pixels = renderer.readback()?;
                rgba.clear();
                let stride = pixels.width as usize * 4;
                for row in pixels.data.chunks_exact(stride).rev() {
                    rgba.extend_from_slice(row);
                }
            }
            Self::Wgpu {
                renderer, readback, ..
            } => {
                renderer.render(session)?;
                // Readback waits for the copy after all rendering on this queue.
                // It strips row padding and normalizes BGRA if needed.
                readback.read_into(
                    renderer.device(),
                    renderer.queue(),
                    renderer.native_texture(),
                    rgba,
                )?;
            }
        }
        Ok(())
    }
    pub(super) fn finish(&mut self) -> Result<()> {
        if let Self::Egl {
            renderer, device, ..
        } = self
        {
            let stats = renderer.stats()?;
            if stats.failures != 0 || stats.leases != stats.releases || stats.skipped != 0 {
                return Err(format!("unexpected EGL counters: {stats:?}").into());
            }
            renderer.close()?;
            device.close()?;
        }
        Ok(())
    }
}
