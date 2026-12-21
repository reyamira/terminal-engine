use super::{
    GpuRenderer, GpuResources, PresentationDamageStats, PresentationReceipt, PresentationRect,
    PresentationTarget, Result, Source, invalid,
};
use std::rc::Rc;

/// One submission for renderers sharing a resource pool.
///
/// A batch pins every prepared glyph until submission and borrows each renderer
/// exclusively. Dropping a batch discards its commands and invalidates its views.
/// A failed encode poisons the whole batch; none of its commands can be submitted.
/// Submit or drop a batch before using the pool through another rendering API.
pub struct GpuBatch<'a> {
    resources: GpuResources,
    id: u64,
    encoder: Option<wgpu::CommandEncoder>,
    renderers: Vec<&'a mut GpuRenderer>,
    receipts: Vec<PresentationReceipt>,
    failure: Option<crate::Error>,
    submitted: bool,
}

impl<'a> GpuBatch<'a> {
    pub fn new(resources: &GpuResources) -> Result<Self> {
        if let Some(error) = resources.device_loss() {
            return Err(error);
        }
        resources.ensure_unbatched()?;
        resources.trim_caches_if_needed()?;
        let mut shared = resources.0.borrow_mut();
        let id = shared.begin_batch()?;
        let encoder = shared
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("terminal render batch"),
            });
        Ok(Self {
            resources: resources.clone(),
            id,
            encoder: Some(encoder),
            renderers: Vec::new(),
            receipts: Vec::new(),
            failure: None,
            submitted: false,
        })
    }

    /// Encode an update to the renderer's native output without presentation.
    pub fn encode<'s>(
        &mut self,
        renderer: &'a mut GpuRenderer,
        source: impl Into<Source<'s>>,
    ) -> Result<()> {
        self.encode_renderer(renderer, source.into()).map(|_| ())
    }

    /// Encode an update and full presentation into an application-owned texture.
    pub fn render<'s>(
        &mut self,
        renderer: &'a mut GpuRenderer,
        source: impl Into<Source<'s>>,
        target: &wgpu::Texture,
    ) -> Result<()> {
        let index = self.encode_renderer(renderer, source.into())?;
        let result = self.renderers[index].encode_present(self.encoder.as_mut().unwrap(), target);
        self.finish_encode(result)
    }

    /// Update and present inside a host viewport without scaling terminal cells.
    /// See [`GpuRenderer::encode_present_at`] for clipping and fill behavior.
    pub fn render_at<'s>(
        &mut self,
        renderer: &'a mut GpuRenderer,
        source: impl Into<Source<'s>>,
        target: &wgpu::Texture,
        rect: PresentationRect,
        fill: [u8; 4],
    ) -> Result<()> {
        let index = self.encode_renderer(renderer, source.into())?;
        let result = self.renderers[index].encode_present_at(
            self.encoder.as_mut().unwrap(),
            target,
            rect,
            fill,
        );
        self.finish_encode(result)
    }

    /// Replace a target's pixels with a straight-alpha sRGB color.
    pub fn clear(&mut self, target: &wgpu::Texture, color: [u8; 4]) -> Result<()> {
        self.fill_rect(
            target,
            PresentationRect {
                x: 0,
                y: 0,
                width: target.width(),
                height: target.height(),
            },
            color,
        )
    }

    /// Replace pixels inside a clipped host rectangle, without changing its margins.
    /// The target requires RENDER_ATTACHMENT. Colors use straight-alpha sRGB bytes.
    pub fn fill_rect(
        &mut self,
        target: &wgpu::Texture,
        rect: PresentationRect,
        color: [u8; 4],
    ) -> Result<()> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let result = super::present::encode_fill(
            &self.resources,
            self.encoder.as_mut().unwrap(),
            target,
            rect,
            color,
        );
        self.finish_encode(result)
    }

    /// Encode an update and commit retained presentation only after submission.
    pub fn render_damage<'s>(
        &mut self,
        renderer: &'a mut GpuRenderer,
        source: impl Into<Source<'s>>,
        target: &PresentationTarget,
    ) -> Result<PresentationDamageStats> {
        let index = self.encode_renderer(renderer, source.into())?;
        let result =
            self.renderers[index].encode_present_damage(self.encoder.as_mut().unwrap(), target);
        let receipt = self.finish_encode(result)?;
        let stats = receipt.stats();
        self.receipts.push(receipt);
        Ok(stats)
    }

    fn encode_renderer(
        &mut self,
        renderer: &'a mut GpuRenderer,
        source: Source<'_>,
    ) -> Result<usize> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if !Rc::ptr_eq(&self.resources.0, &renderer.resources.0) {
            return self.finish_encode(Err(invalid(
                "GPU batch renderer uses a different resource pool",
            )));
        }
        let index = self.renderers.len();
        self.renderers.push(renderer);
        let result = match self.resources.device_loss() {
            Some(error) => Err(error),
            None => {
                self.renderers[index].encode_inner(source, self.encoder.as_mut().unwrap(), None)
            }
        };
        self.finish_encode(result)?;
        Ok(index)
    }

    fn finish_encode<T>(&mut self, result: Result<T>) -> Result<T> {
        let result = result.and_then(|value| match self.resources.device_loss() {
            Some(error) => Err(error),
            None => Ok(value),
        });
        if let Err(error) = &result {
            self.failure = Some(error.clone());
            self.encoder = None;
        }
        result
    }

    /// Submit all commands once. This does not wait for GPU completion.
    /// The index is absent if submission did not start or the backend cannot provide one.
    pub fn submit(mut self) -> Result<Option<wgpu::SubmissionIndex>> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if let Some(error) = self.resources.device_loss() {
            return Err(error);
        }
        let commands = self.encoder.take().unwrap().finish();
        let queue = self.resources.0.borrow().queue.clone();
        let submission = queue.submit([commands]);
        for receipt in self.receipts.drain(..) {
            receipt.commit();
        }
        self.submitted = true;
        Ok(submission)
    }
}

impl Drop for GpuBatch<'_> {
    fn drop(&mut self) {
        // Discard encoded references before making their atlas slots reusable.
        self.encoder = None;
        if !self.submitted {
            for renderer in &mut self.renderers {
                renderer.invalidate();
            }
        }
        let mut shared = self.resources.0.borrow_mut();
        if shared.active_batch == Some(self.id) {
            shared.active_batch = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wgpu_renderer::{
        Readback, RenderOptions, TARGET_USAGE,
        resources::FORMAT,
        tests::{native_device, target},
    };
    use crate::{Session, SessionOptions};

    #[test]
    fn native_batch_matches_serial_and_recovers_discarded_commands() -> Result<()> {
        let (device, queue) = native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let serial_resources = GpuResources::new(&device, &queue);
        let options = RenderOptions {
            font_size: 30.0,
            cell_width: 20,
            cell_height: 40,
            baseline: 30.0,
            padding: 2,
            show_cursor: false,
            ..Default::default()
        };
        let (width, height) = options.dimensions(16, 2)?;
        let mut sessions = Vec::new();
        let mut renderers = Vec::new();
        let mut serial = Vec::new();
        let mut targets = Vec::new();
        for index in 0..12 {
            let mut session = Session::replay(SessionOptions {
                columns: 16,
                rows: 2,
                shell_integration: false,
                ..Default::default()
            })?;
            session.feed(b"\x1b[?25l")?;
            let text: String = (0..30)
                .map(|offset| char::from_u32(0x100 + index * 30 + offset).unwrap())
                .collect();
            session.feed(text.as_bytes())?;
            sessions.push(session);
            renderers.push(resources.renderer(options.clone())?);
            serial.push(serial_resources.renderer(options.clone())?);
            targets.push(target(&device, width, height, FORMAT, TARGET_USAGE));
        }
        let mut readback = Readback::new(&device, width, height)?;
        let mut baseline = Vec::new();
        for (renderer, session) in serial.iter_mut().zip(&mut sessions) {
            renderer.render(session)?;
            baseline.push(readback.read(&device, &queue, renderer.native_texture())?);
        }
        {
            let mut batch = GpuBatch::new(&resources)?;
            assert!(GpuBatch::new(&resources).is_err());
            for ((renderer, session), target) in
                renderers.iter_mut().zip(&mut sessions).zip(&targets)
            {
                batch.render(renderer, session, target)?;
            }
            batch.submit()?;
        }
        for (target, expected) in targets.iter().zip(&baseline) {
            assert_eq!(&readback.read(&device, &queue, target)?, expected);
        }

        // Abandoned updates must repaint even when the source is unchanged later.
        for session in &mut sessions {
            session.feed(b"\x1b[H\x1b[41mchanged\x1b[0m")?;
        }
        {
            let mut batch = GpuBatch::new(&resources)?;
            for ((renderer, session), target) in
                renderers.iter_mut().zip(&mut sessions).zip(&targets)
            {
                batch.render(renderer, session, target)?;
            }
        }
        let invalid_target = target(&device, 1, 1, FORMAT, TARGET_USAGE);
        {
            let mut batch = GpuBatch::new(&resources)?;
            let mut pairs = renderers.iter_mut().zip(&mut sessions);
            let (first, source) = pairs.next().unwrap();
            batch.render(first, source, &targets[0])?;
            let (second, source) = pairs.next().unwrap();
            assert!(batch.render(second, source, &invalid_target).is_err());
            assert!(batch.submit().is_err());
        }
        {
            let mut batch = GpuBatch::new(&resources)?;
            for ((renderer, session), target) in
                renderers.iter_mut().zip(&mut sessions).zip(&targets)
            {
                batch.render(renderer, session, target)?;
            }
            batch.submit()?;
        }
        for (((renderer, session), target), old) in serial
            .iter_mut()
            .zip(&mut sessions)
            .zip(&targets)
            .zip(&baseline)
        {
            renderer.render(session)?;
            let expected = readback.read(&device, &queue, renderer.native_texture())?;
            assert_ne!(&expected, old);
            assert_eq!(readback.read(&device, &queue, target)?, expected);
        }
        Ok(())
    }
}
