use super::{GpuRenderer, GpuResources, Result};
use std::rc::Rc;

impl GpuRenderer {
    /// Rebuild on an application-owned replacement device, without reading GPU memory.
    ///
    /// The next source redraws the output. External targets and presentation receipts
    /// belong to the old device and are discarded. Bind a new external target after
    /// recovery. Font, cursor, search, IME, background and shader policies survive.
    /// Previously loaded font-file bytes survive file changes or removal.
    /// Failure leaves this renderer unchanged. The host owns adapter/device selection.
    pub async fn recover(&mut self, resources: &GpuResources) -> Result<()> {
        self.resources.ensure_unbatched()?;
        let mut replacement = self.recovery_renderer(resources).await?;
        replacement.take_scene_from(self);
        *self = replacement;
        Ok(())
    }

    /// Move to a replacement device without waiting. Postprocessing stops until the
    /// host prepares and installs its chain again; everything else behaves as in
    /// [`Self::recover`]. Use this when the renderer cannot stay borrowed across
    /// an `await`.
    pub fn rebind(&mut self, resources: &GpuResources) -> Result<()> {
        self.resources.ensure_unbatched()?;
        resources.ensure_unbatched()?;
        let mut replacement = Self::new_with_target(
            resources,
            self.scene.options.clone(),
            Some(self.font_data()),
            self.targets_evicted,
        )?;
        replacement.take_scene_from(self);
        replacement.effects.keep_clock(&self.effects);
        *self = replacement;
        Ok(())
    }

    /// Change fonts, sizes or colors on the same device, keeping postprocessing,
    /// host layers, focus, IME and hover state. `None` keeps the current font bytes.
    /// An external target returns to an internal one. Failure changes nothing.
    pub fn reconfigure(
        &mut self,
        options: super::RenderOptions,
        fonts: Option<Vec<std::sync::Arc<Vec<u8>>>>,
    ) -> Result<()> {
        self.resources.ensure_unbatched()?;
        let fonts = fonts.unwrap_or_else(|| self.font_data());
        let mut next = Self::new_with_target(
            &self.resources,
            options.clone(),
            Some(fonts),
            self.targets_evicted,
        )?;
        next.take_scene_from(self);
        next.scene.options = options;
        next.effects = std::mem::take(&mut self.effects);
        next.layers = std::mem::take(&mut self.layers);
        *self = next;
        Ok(())
    }

    fn font_data(&self) -> Vec<std::sync::Arc<Vec<u8>>> {
        self.resources
            .0
            .borrow()
            .text_groups
            .iter()
            .find(|(_, _, group)| group.as_ptr() == Rc::as_ptr(&self.text_group))
            .expect("a live renderer retains its text group")
            .1
            .clone()
    }

    pub(super) async fn recovery_renderer(&self, resources: &GpuResources) -> Result<Self> {
        resources.ensure_unbatched()?;
        let mut replacement = Self::new_with_target(
            resources,
            self.scene.options.clone(),
            Some(self.font_data()),
            self.targets_evicted,
        )?;
        replacement.restore_effects_from(self).await?;
        Ok(replacement)
    }

    pub(super) fn take_scene_from(&mut self, previous: &mut Self) {
        std::mem::swap(&mut self.scene, &mut previous.scene);
        self.scene.resources = self.text_group.borrow().text.clone();
        self.coverage.set_enabled(previous.coverage.enabled());
        self.invalidate();
    }
}

impl Drop for GpuRenderer {
    fn drop(&mut self) {
        // A weak pool key must not retain font bytes after its final renderer.
        // The renderer's own text-group handle is still alive during Drop.
        if let Ok(mut shared) = self.resources.0.try_borrow_mut() {
            shared.text_groups.retain(|(_, _, group)| {
                group.strong_count() != 0
                    && !(group.as_ptr() == Rc::as_ptr(&self.text_group)
                        && group.strong_count() == 1)
            });
            shared.native_images.trim_caches();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Session, SessionOptions,
        wgpu_renderer::{
            PostprocessShader, Readback, RenderOptions, TARGET_USAGE, resources::FORMAT,
        },
    };

    #[test]
    fn recovery_rebuilds_shaders_and_releases_external_target() -> Result<()> {
        let (device, queue) = super::super::tests::native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let seed = resources.renderer(RenderOptions::default())?;
        let font = {
            let group = seed.text_group.borrow();
            let text = group.text.borrow();
            let face = text.fonts.db().faces().next().unwrap();
            text.fonts
                .db()
                .with_face_data(face.id, |bytes, _| bytes.to_vec())
                .unwrap()
        };
        drop(seed);
        let font_file = tempfile::NamedTempFile::new()?;
        std::fs::write(font_file.path(), font)?;
        let mut renderer = resources.renderer(RenderOptions {
            show_cursor: false,
            load_system_fonts: false,
            font_files: vec![font_file.path().to_owned()],
            ..Default::default()
        })?;
        renderer.set_composition(Some(crate::render_core::ImeComposition {
            text: "xy".into(),
            caret: Some(1),
            selection: Some(0..1),
            ..Default::default()
        }))?;
        pollster::block_on(renderer.set_postprocess_shaders(&[PostprocessShader::new(
            "fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> { return vec4<f32>(color.b, color.r, color.g, color.a); }",
        )]))?;
        let mut session = Session::replay(SessionOptions {
            columns: 3,
            rows: 2,
            ..Default::default()
        })?;
        session.feed(b"\x1b[41m\x1b[2J\x1b[HABC")?;
        renderer.render(&mut session)?;
        let width = renderer.native_texture().width();
        let height = renderer.native_texture().height();
        renderer.set_target(super::super::tests::target(
            &device,
            width,
            height,
            FORMAT,
            TARGET_USAGE,
        ))?;
        renderer.render(&mut session)?;
        let expected = Readback::new(&device, width, height)?.read(
            &device,
            &queue,
            renderer.native_texture(),
        )?;
        let expected_rect = renderer.ime_rect();
        assert!(expected_rect.is_some());
        std::fs::remove_file(font_file.path())?;
        resources
            .device_loss_notifier()
            .notify(wgpu::DeviceLostReason::Unknown, "test recovery");
        let old_texture = renderer.native_texture().clone();
        assert!(pollster::block_on(renderer.recover(&resources)).is_err());
        assert_eq!(renderer.native_texture(), &old_texture);
        let (next_device, next_queue) = super::super::tests::native_device()?;
        let replacement = GpuResources::new(&next_device, &next_queue);
        device.destroy();
        pollster::block_on(renderer.recover(&replacement))?;
        assert_eq!(renderer.memory_usage().external_texture_bytes, 0);
        renderer.render(&mut session)?;
        let actual = Readback::new(&next_device, width, height)?.read(
            &next_device,
            &next_queue,
            renderer.native_texture(),
        )?;
        assert_eq!(actual, expected);
        assert_eq!(renderer.ime_rect(), expected_rect);
        assert!(resources.0.borrow().text_groups.is_empty());
        Ok(())
    }
}
