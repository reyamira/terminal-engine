use super::{Session, inspection};
use crate::{
    PtySize, Result, images,
    model::{CursorDefaults, Frame, FrameOptions, ImageResource, Theme, ThemeReport},
    transport::Outbound,
    vt,
};
use libghostty_vt::mode::Mode;
#[cfg(feature = "native-offscreen")]
use libghostty_vt::offscreen::{
    GpuAppearance, GpuFontOptions, GpuFrame, GpuImeRect, GpuMetrics, GpuPixels, GpuRenderer,
};
use std::io;
#[cfg(feature = "native-offscreen")]
use std::time::Instant;

impl Session {
    pub fn cursor_defaults(&self) -> CursorDefaults {
        self.cursor_defaults
    }

    pub fn set_cursor_defaults(&mut self, defaults: CursorDefaults) -> Result<()> {
        inspection::apply_cursor_defaults(&mut self.terminal, defaults)?;
        self.cursor_defaults = defaults;
        self.views.set_cursor_defaults(defaults);
        self.changed();
        self.refresh()?;
        Ok(())
    }

    /// Apply queued owned output at the old size before resizing the transport.
    /// Later arrivals remain queued for the next owner turn.
    /// Attached hosts must feed earlier output before calling this method.
    pub fn resize(
        &mut self,
        columns: u32,
        rows: u32,
        cell_width: u32,
        cell_height: u32,
    ) -> Result<()> {
        let size = PtySize::new(columns, rows, cell_width, cell_height)?;
        if (self.columns, self.rows, self.cell_width, self.cell_height)
            == (columns, rows, cell_width, cell_height)
        {
            return self.check_reply();
        }
        self.check_reply()?;
        #[cfg(feature = "pty")]
        {
            // The sealed tail prevents later arrivals from extending this barrier.
            let mut remaining = self.begin_tick();
            while remaining != 0 {
                let count = self.consume_output()?;
                if count == 0 {
                    break;
                }
                remaining = remaining.saturating_sub(count);
            }
        }
        let live = self.is_alive();
        let resize_transport = |size: PtySize| -> io::Result<()> {
            if !live {
                return Ok(());
            }
            #[cfg(feature = "pty")]
            if let Some(pty) = &self.pty {
                return pty.resize(size.columns, size.rows, size.width, size.height);
            }
            if let Outbound::Attached { host, .. } = &*self.outbound {
                host.borrow_mut().resize(size)
            } else {
                Ok(())
            }
        };
        resize_transport(size)?;
        if live {
            // Native resize can synchronously emit a size report.
            self.effects.borrow_mut().stream.resize(size);
        }
        if let Err(error) = self
            .terminal
            .resize(size.columns, size.rows, cell_width, cell_height)
        {
            let old = PtySize::new(self.columns, self.rows, self.cell_width, self.cell_height)?;
            if let Err(rollback) = resize_transport(old) {
                return Err(format!("{error}; restoring PTY size failed: {rollback}").into());
            }
            if live {
                self.effects.borrow_mut().stream.resize(old);
            }
            return Err(error.into());
        }
        if !live {
            self.effects.borrow_mut().stream.resize(size);
        }
        self.columns = columns;
        self.rows = rows;
        self.cell_width = cell_width;
        self.cell_height = cell_height;
        self.views.resize(columns, rows, cell_width, cell_height);
        #[cfg(feature = "recording")]
        self.record_change(|recorder| recorder.resize(size));
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        self.check_reply()
    }

    pub fn theme(&self) -> Result<ThemeReport> {
        vt::theme_report(&self.terminal)
    }

    pub fn set_theme(&mut self, theme: &Theme) -> Result<()> {
        let previous = vt::color_scheme(&self.terminal);
        vt::apply_theme(&mut self.terminal, theme)?;
        self.views.set_theme(theme);
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        let scheme = vt::color_scheme(&self.terminal);
        if self.is_alive()
            && self.reply_policy == crate::ReplyPolicy::Native
            && previous != scheme
            && self.terminal.mode(Mode::COLOR_SCHEME_REPORT)?
        {
            if let Some(scheme) = scheme {
                let mut bytes = [0; 16];
                let size = scheme.encode(&mut bytes)?;
                let bytes = &bytes[..size];
                if self.outbound.report(bytes)? {
                    self.effects.borrow_mut().stream.reply(bytes);
                }
            }
        }
        self.check_reply()
    }

    pub fn frame(&mut self) -> Result<&Frame> {
        self.frame_with_options(FrameOptions::default())
    }

    pub fn frame_with_options(&mut self, options: FrameOptions) -> Result<&Frame> {
        self.refresh()?;
        self.renderer.update(
            &self.terminal,
            &mut self.native_render,
            vt::RenderUpdate {
                revision: self.revision,
                capture: Some(options),
                ..Default::default()
            },
        )?;
        Ok(&self.renderer.frame)
    }

    /// Effective Kitty image budget in bytes for the active screen.
    /// Both screens receive the same budget during creation and restore.
    pub fn image_storage_limit(&self) -> Result<u64> {
        self.terminal
            .kitty_image_storage_limit()
            .map_err(crate::Error::from)
    }

    pub fn with_image<R>(
        &self,
        id: u32,
        visitor: impl FnOnce(ImageResource<'_>) -> R,
    ) -> Result<R> {
        images::with_resource(&self.terminal, id, visitor)
    }

    #[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
    pub(crate) fn with_render_search<T>(
        &mut self,
        read: impl FnOnce(
            &libghostty_vt::Terminal<'_, '_>,
            &mut libghostty_vt::search::Search<'_>,
            &mut libghostty_vt::search::MatchBuffer,
        ) -> Result<T>,
    ) -> Result<T> {
        read(&self.terminal, &mut self.search, &mut self.match_buffer)
    }
}

#[cfg(feature = "native-offscreen")]
impl Session {
    /// Render the same native terminal. The lease borrows only the renderer.
    /// Call tick independently, including while consumers are paused or hidden.
    pub fn render_gpu<'a>(&mut self, gpu: &'a mut GpuRenderer) -> Result<Option<GpuFrame<'a>>> {
        let metrics = gpu.metrics();
        if (self.cell_width, self.cell_height) != (metrics.width, metrics.height) {
            return Err("resize Session to the GPU font's cell metrics before rendering".into());
        }
        self.refresh()?;
        gpu.set_preedit(&self.renderer.frame.preedit)?;
        self.search.feed(&self.terminal)?;
        gpu.set_search(&self.terminal, Some(&self.search))?;
        let blinking = self.renderer.frame.cursor.blink && self.renderer.frame.cursor.visible;
        gpu.render(
            &mut self.terminal,
            &mut self.native_render,
            blinking,
            self.gpu_activity,
        )
        .map_err(Into::into)
    }

    /// Optional screenshot readback, separate from leased GPU presentation.
    pub fn capture_gpu<'a>(&mut self, gpu: &'a mut GpuRenderer) -> Result<GpuPixels<'a>> {
        drop(self.render_gpu(gpu)?);
        gpu.readback().map_err(Into::into)
    }

    /// Change native fonts and physical DPI, then resize VT and any running PTY.
    /// The grid keeps its current column and row count.
    pub fn set_gpu_font(
        &mut self,
        gpu: &mut GpuRenderer,
        options: &GpuFontOptions,
    ) -> Result<GpuMetrics> {
        let grid = (self.columns, self.rows);
        self.set_gpu_font_with_grid(gpu, options, |_| Ok(grid))
    }

    /// Measure the font, then apply one final grid and pixel geometry.
    /// The callback computes the grid without mutating the terminal or renderer.
    pub fn set_gpu_font_with_grid(
        &mut self,
        gpu: &mut GpuRenderer,
        options: &GpuFontOptions,
        grid: impl FnOnce(GpuMetrics) -> Result<(u32, u32)>,
    ) -> Result<GpuMetrics> {
        let previous = (gpu.font_options() != options).then(|| gpu.font_options().clone());
        let geometry = (self.columns, self.rows, self.cell_width, self.cell_height);
        let measured = gpu.set_font(options)?;
        let result = grid(measured).and_then(|(columns, rows)| {
            self.resize(columns, rows, measured.width, measured.height)
        });
        if let Err(error) = result {
            // A callback error after committed geometry must keep its matching font.
            if geometry != (self.columns, self.rows, self.cell_width, self.cell_height) {
                return Err(error);
            }
            if let Some(previous) = previous {
                return match gpu.set_font(&previous) {
                    Ok(_) => Err(error),
                    Err(rollback) => {
                        Err(format!("{error}; restoring GPU font failed: {rollback}").into())
                    }
                };
            }
            return Err(error);
        }
        Ok(measured)
    }

    /// Resize using measured physical GPU cells, not logical frontend pixels.
    pub fn resize_to_gpu(&mut self, gpu: &GpuRenderer, columns: u32, rows: u32) -> Result<()> {
        let measured = gpu.metrics();
        self.resize(columns, rows, measured.width, measured.height)
    }

    pub fn set_gpu_appearance(
        &mut self,
        gpu: &mut GpuRenderer,
        appearance: &GpuAppearance,
    ) -> Result<()> {
        gpu.set_appearance(appearance).map_err(Into::into)
    }

    /// Physical texture-relative candidate-window anchor. The frontend supplies
    /// the host window transform and communicates with the OS input method.
    pub fn gpu_ime_rect(&mut self, gpu: &mut GpuRenderer) -> Result<Option<GpuImeRect>> {
        let measured = gpu.metrics();
        if (self.cell_width, self.cell_height) != (measured.width, measured.height) {
            return Err(
                "resize Session to the GPU font's cell metrics before querying geometry".into(),
            );
        }
        self.refresh()?;
        gpu.set_preedit(&self.renderer.frame.preedit)?;
        gpu.ime_rect(&mut self.terminal, &mut self.native_render)
            .map_err(Into::into)
    }

    /// Earliest scheduled cursor or Kitty animation wake. PTY output wakes
    /// remain the engine's responsibility; this method does not poll a PTY.
    pub fn gpu_deadline(&self, gpu: &GpuRenderer) -> Option<Instant> {
        gpu_deadline(self.next_deadline(), gpu)
    }
}

#[cfg(feature = "native-offscreen")]
pub(super) fn gpu_deadline(animation: Option<Instant>, gpu: &GpuRenderer) -> Option<Instant> {
    match (animation, gpu.next_deadline()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}
