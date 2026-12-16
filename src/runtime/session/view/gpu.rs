use super::{View, replica::Replica};
use crate::Result;
use libghostty_vt::offscreen::{
    GpuAppearance, GpuFontOptions, GpuFrame, GpuMetrics, GpuPixels, GpuRenderer,
};
use std::time::Instant;

impl View {
    /// Render this observer's viewport, selection, and search without owner input.
    /// Keep one renderer per view. A lease borrows only the renderer, not the view
    /// or its source. Rendering after detach or bind resets native caches in place.
    /// The source owns columns and rows; renderer font metrics set texture pixels.
    /// Call this at `gpu_deadline`, including while the renderer is hidden.
    pub fn render_gpu<'a>(&mut self, gpu: &'a mut GpuRenderer) -> Result<Option<GpuFrame<'a>>> {
        self.advance_animation()?;
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        let Replica {
            terminal,
            native_render,
            search,
            gpu_activity,
            ..
        } = &mut *replica;
        gpu.attach(terminal)?;
        gpu.set_preedit("")?;
        search.feed(terminal)?;
        gpu.set_search(terminal, Some(search))?;
        let cursor = native_render.update(terminal)?.cursor()?;
        let blinking = cursor.blinking && cursor.visible && cursor.viewport.is_some();
        gpu.render(terminal, native_render, blinking, *gpu_activity)
            .map_err(Into::into)
    }

    /// Diagnostic readback, separate from leased GPU presentation.
    pub fn capture_gpu<'a>(&mut self, gpu: &'a mut GpuRenderer) -> Result<GpuPixels<'a>> {
        drop(self.render_gpu(gpu)?);
        gpu.readback().map_err(Into::into)
    }

    /// Change this renderer's font and DPI without resizing the source or replica.
    /// The source grid remains authoritative; only physical texture size changes.
    pub fn set_gpu_font(
        &mut self,
        gpu: &mut GpuRenderer,
        options: &GpuFontOptions,
    ) -> Result<GpuMetrics> {
        gpu.set_font(options).map_err(Into::into)
    }

    /// Change renderer-only style without changing source or other view colors.
    pub fn set_gpu_appearance(
        &mut self,
        gpu: &mut GpuRenderer,
        appearance: &GpuAppearance,
    ) -> Result<()> {
        gpu.set_appearance(appearance).map_err(Into::into)
    }

    /// Earliest Kitty animation, cursor blink, or synchronized-output reset wake.
    /// Source output wakes remain the caller's responsibility.
    pub fn gpu_deadline(&self, gpu: &GpuRenderer) -> Option<Instant> {
        super::super::render::gpu_deadline(self.next_deadline(), gpu)
    }
}

#[cfg(test)]
mod tests;
