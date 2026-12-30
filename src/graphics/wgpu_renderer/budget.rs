#[cfg(test)]
use super::resources::FORMAT;
use super::{
    GpuRenderer, GpuResources, Result, TextGroup, TextRenderer,
    resources::{PAINT_FORMAT, Resources},
};
use glyphon::TextAtlas;

/// Retained resource payloads, not driver or allocator residency.
///
/// Textures and buffers use their allocated sizes. CPU cache bytes are estimates;
/// font databases, pipelines, bind groups and allocator overhead are excluded.
/// External targets are reported separately and are not charged to this pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuMemoryUsage {
    pub texture_bytes: u64,
    pub buffer_bytes: u64,
    pub cache_bytes: u64,
    pub external_texture_bytes: u64,
}

impl GpuMemoryUsage {
    pub fn total_bytes(self) -> u64 {
        self.texture_bytes
            .saturating_add(self.buffer_bytes)
            .saturating_add(self.cache_bytes)
    }
}

fn texture_bytes(texture: &wgpu::Texture) -> u64 {
    // Renderer-owned textures are single-mip, single-sample RGBA8 images.
    u64::from(texture.width()) * u64::from(texture.height()) * 4
}

fn vector_bytes<T>(values: &Vec<T>) -> u64 {
    (values.capacity() * std::mem::size_of::<T>()) as u64
}

fn rebuild_group(group: &mut TextGroup, shared: &Resources) {
    if group.cache_trimmed && group.text.borrow().cache_bytes() == 0 {
        return;
    }
    group.atlas = TextAtlas::with_color_mode(
        &shared.device,
        &shared.queue,
        &shared.cache,
        PAINT_FORMAT,
        glyphon::ColorMode::Accurate,
    );
    group.text.borrow_mut().trim_caches();
    group.cache_trimmed = true;
}

impl GpuResources {
    /// Shared glyph resources. Add each renderer's usage exactly once.
    pub fn memory_usage(&self) -> GpuMemoryUsage {
        let shared = self.0.borrow();
        let mut usage = GpuMemoryUsage::default();
        for (_, _, group) in &shared.text_groups {
            if let Some(group) = group.upgrade() {
                let group = group.borrow();
                usage.texture_bytes = usage
                    .texture_bytes
                    .saturating_add(group.atlas.allocation_bytes());
                usage.cache_bytes = usage
                    .cache_bytes
                    .saturating_add(group.text.borrow().cache_bytes());
            }
        }
        let images = shared.native_images.memory_usage();
        usage.texture_bytes = usage.texture_bytes.saturating_add(images.texture_bytes);
        usage.buffer_bytes = usage.buffer_bytes.saturating_add(images.buffer_bytes);
        usage.cache_bytes = usage.cache_bytes.saturating_add(images.cache_bytes);
        usage
    }

    /// Rebuild shared glyph caches at their minimum size.
    ///
    /// Submit previous encoded commands first. This allocates replacement atlas
    /// textures but does not submit commands. Existing output pixels stay valid;
    /// each renderer rebuilds its scene and glyph state on its next update.
    /// Dropping the last renderer releases its group without this allocation.
    pub fn trim_caches(&self) -> Result<()> {
        self.ensure_unbatched()?;
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        let mut shared = self.0.borrow_mut();
        shared
            .text_groups
            .retain(|(_, _, group)| group.strong_count() != 0);
        shared.native_images.trim_caches();
        for (_, _, group) in &shared.text_groups {
            if let Some(group) = group.upgrade() {
                rebuild_group(&mut group.borrow_mut(), &shared);
            }
        }
        Ok(())
    }

    pub(super) fn trim_caches_if_needed(&self) -> Result<()> {
        self.ensure_unbatched()?;
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        let mut shared = self.0.borrow_mut();
        shared
            .text_groups
            .retain(|(_, _, group)| group.strong_count() != 0);
        shared.native_images.trim_caches();
        for (_, _, group) in &shared.text_groups {
            if let Some(group) = group.upgrade() {
                let mut group = group.borrow_mut();
                let needs_trim = group.text.borrow_mut().cache_needs_trim();
                if needs_trim {
                    rebuild_group(&mut group, &shared);
                }
            }
        }
        Ok(())
    }
}

impl GpuRenderer {
    /// Renderer-local allocations, excluding the pool's shared glyph resources.
    pub fn memory_usage(&self) -> GpuMemoryUsage {
        let output = texture_bytes(&self.texture);
        let geometry_bytes = self.scene.rows.iter().fold(
            vector_bytes(&self.scene.rows).saturating_add(vector_bytes(&self.scene.dirty)),
            |bytes, row| {
                bytes
                    .saturating_add(vector_bytes(&row.backgrounds))
                    .saturating_add(vector_bytes(&row.underlines))
                    .saturating_add(vector_bytes(&row.glyphs))
                    .saturating_add(vector_bytes(&row.decorations))
                    .saturating_add(vector_bytes(&row.text))
            },
        );
        let mut usage = GpuMemoryUsage {
            texture_bytes: if self.external_target { 0 } else { output },
            external_texture_bytes: self
                .layers
                .texture_bytes()
                .saturating_add(if self.external_target { output } else { 0 }),
            // Positioned bindings retain immutable placement uniforms.
            buffer_bytes: self
                .vertex_buffer
                .size()
                .saturating_add(self.text_renderer.allocation_bytes())
                .saturating_add(self.viewport.allocation_bytes())
                .saturating_add(
                    self.presentation_bindings
                        .borrow()
                        .values()
                        .map(super::present::PresentationBinding::allocation_bytes)
                        .sum::<u64>(),
                ),
            cache_bytes: geometry_bytes.saturating_add(vector_bytes(&self.vertices)),
        };
        if self.paint_texture != self.texture {
            usage.texture_bytes = usage
                .texture_bytes
                .saturating_add(texture_bytes(&self.paint_texture));
        }
        if let Some(previous) = &self.previous_output
            && *previous != self.texture
            && *previous != self.paint_texture
        {
            if self.previous_output_external {
                usage.external_texture_bytes = usage
                    .external_texture_bytes
                    .saturating_add(texture_bytes(previous));
            } else {
                usage.texture_bytes = usage.texture_bytes.saturating_add(texture_bytes(previous));
            }
        }
        let images = self.images.memory_usage();
        let effects = self.effects.memory_usage();
        usage.texture_bytes = usage
            .texture_bytes
            .saturating_add(images.texture_bytes)
            .saturating_add(effects.texture_bytes)
            .saturating_add(self.coverage.texture_bytes());
        usage.buffer_bytes = usage
            .buffer_bytes
            .saturating_add(images.buffer_bytes)
            .saturating_add(effects.buffer_bytes);
        usage.cache_bytes = usage
            .cache_bytes
            .saturating_add(images.cache_bytes)
            .saturating_add(effects.cache_bytes);
        usage
    }

    /// Release image and geometry caches while preserving the output texture.
    ///
    /// Submit previous commands first. The next update rebuilds native image
    /// textures; trimming never changes the native image retention policy.
    pub fn trim_caches(&mut self) -> Result<()> {
        self.resources.ensure_unbatched()?;
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        self.images.trim(&self.device);
        self.effects.trim_caches();
        self.vertices = Vec::new();
        self.scene.rows = Vec::new();
        self.scene.dirty = Vec::new();
        self.vertex_capacity = 256;
        self.vertex_buffer = Self::vertex_buffer(&self.device, self.vertex_capacity);
        self.text_renderer = TextRenderer::new(
            &mut self.text_group.borrow_mut().atlas,
            &self.device,
            wgpu::MultisampleState::default(),
            None,
        );
        // Cached geometry is stale, but the retained output remains valid,
        // including while DEC synchronized output holds the next scene.
        self.scene.invalidate();
        Ok(())
    }

    pub(super) fn prepare_cache_budget(&mut self) -> Result<()> {
        // Batch creation trims before any glyphs are pinned. A reset here would
        // invalidate glyphs already encoded by another renderer in that batch.
        let shared = self.resources.0.borrow();
        if shared.active_batch.is_none() {
            let mut group = self.text_group.borrow_mut();
            let needs_trim = group.text.borrow_mut().cache_needs_trim();
            if needs_trim {
                rebuild_group(&mut group, &shared);
            }
        }
        drop(shared);
        let epoch = self.text_group.borrow().text.borrow().raster_epoch();
        if self.text_epoch != epoch {
            self.text_renderer = TextRenderer::new(
                &mut self.text_group.borrow_mut().atlas,
                &self.device,
                wgpu::MultisampleState::default(),
                None,
            );
            self.text_epoch = epoch;
            self.scene.invalidate();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Session, SessionOptions, wgpu_renderer::Readback};

    #[test]
    fn shared_and_local_cache_trim_preserve_text_and_image_pixels() -> Result<()> {
        let (device, queue) = super::super::tests::native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let options = super::super::RenderOptions {
            show_cursor: false,
            ..Default::default()
        };
        let mut first = resources.renderer(options.clone())?;
        let initial_shared = resources.memory_usage();
        let mut second = resources.renderer(options)?;
        assert_eq!(resources.memory_usage(), initial_shared);
        let mut session = Session::replay(SessionOptions {
            columns: 8,
            rows: 2,
            shell_integration: false,
            ..Default::default()
        })?;
        session.feed(
            b"\x1b[?25lABcd\x1b[2;1H\x1b_Ga=T,f=32,s=1,v=1,c=2,r=1,z=1,i=7,q=2;/wAAgA==\x1b\\",
        )?;
        first.render(&mut session)?;
        second.render(&mut session)?;
        let width = first.native_texture().width();
        let height = first.native_texture().height();
        let mut readback = Readback::new(&device, width, height)?;
        let expected = readback.read(&device, &queue, first.native_texture())?;
        session.feed(b"\x1b[?2026h\x1b[42m\x1b[2J\x1b[Hheld")?;
        first.render(&mut session)?;
        first.trim_caches()?;
        resources.trim_caches()?;
        for renderer in [&mut first, &mut second] {
            renderer.render(&mut session)?;
            assert_eq!(
                readback.read(&device, &queue, renderer.native_texture())?,
                expected
            );
        }
        session.feed(b"\x1b[?2026l")?;
        first.render(&mut session)?;
        let released = readback.read(&device, &queue, first.native_texture())?;
        assert_ne!(released, expected);
        let expected = released;
        first.trim_caches()?;
        let output_bytes = u64::from(width) * u64::from(height) * 4;
        assert_eq!(first.memory_usage().texture_bytes, output_bytes);
        assert_eq!(
            readback.read(&device, &queue, first.native_texture())?,
            expected
        );
        first.render(&mut session)?;
        assert_eq!(
            readback.read(&device, &queue, first.native_texture())?,
            expected
        );
        first.set_target(super::super::tests::target(
            &device,
            width,
            height,
            FORMAT,
            super::super::TARGET_USAGE,
        ))?;
        let external = first.memory_usage();
        assert_eq!(external.external_texture_bytes, output_bytes);
        Ok(())
    }
}
