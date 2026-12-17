use super::{ManagedFrame, ManagedRenderer, ManagedViewId, ViewVisibility};
use crate::wgpu_renderer::{GpuBatch, Result, Source, invalid};
use std::collections::HashMap;

impl ManagedRenderer {
    /// Render supplied visible views in bounded batches. Missing views stay unchanged.
    /// If a batch fails, earlier submitted batches remain valid. Use [`GpuBatch`]
    /// directly for a single all-or-nothing submission.
    ///
    /// Inactive inputs do not capture frames, upload resources, or encode commands.
    /// Supply retained hidden sources at their output-hold deadlines so the mode
    /// can expire without a draw.
    /// Visible sources must occur at most once. Every identifier must be registered.
    /// A view restored after eviction receives a fresh full render of its latest source.
    pub fn render<'s>(
        &mut self,
        sources: impl IntoIterator<Item = (ManagedViewId, Source<'s>)>,
    ) -> Result<ManagedFrame> {
        let result = self.render_inner(sources);
        self.pressure();
        result
    }

    fn render_inner<'s>(
        &mut self,
        sources: impl IntoIterator<Item = (ManagedViewId, Source<'s>)>,
    ) -> Result<ManagedFrame> {
        self.resources.ensure_unbatched()?;
        // Keyed inputs let callers use sessions in any order while the batch holds
        let mut pending = HashMap::new();
        for (id, mut source) in sources {
            let index = self
                .entries
                .binary_search_by_key(&id, |entry| entry.id)
                .map_err(|_| invalid("unknown managed view"))?;
            let entry = &mut self.entries[index];
            if !entry.visibility.is_visible() {
                if let Some(renderer) = &mut entry.renderer
                    && renderer.synchronized_output().active
                    && renderer.scene.sync.same_source(&source)
                {
                    renderer.scene.hold(&mut source)?;
                }
                continue;
            }
            if pending.insert(id, source).is_some() {
                return Err(invalid("duplicate managed view input"));
            }
        }
        let visible_count = pending.len();
        if visible_count == 0 {
            let pressure = self.reclaim()?;
            return Ok(ManagedFrame {
                submission: None,
                rendered_views: 0,
                restored_views: 0,
                pressure,
            });
        }
        let mut restored_views = 0;
        // Create every needed renderer before acquiring the pool's active batch.
        for entry in &mut self.entries {
            if entry.visibility.is_visible()
                && pending.contains_key(&entry.id)
                && entry.renderer.is_none()
            {
                let mut renderer = self.resources.renderer(entry.options.clone())?;
                renderer.set_focused(entry.visibility == ViewVisibility::VisibleFocused);
                renderer.set_cursor_visible(entry.visibility.is_visible());
                entry.renderer = Some(renderer);
                restored_views += 1;
            }
        }
        self.clock = self.clock.saturating_add(1);
        let mut visible = self
            .entries
            .iter_mut()
            .filter_map(|entry| pending.remove(&entry.id).map(|source| (entry, source)));
        let mut submission = None;
        for _ in 0..visible_count.div_ceil(self.batch_size.get()) {
            let mut batch = GpuBatch::new(&self.resources)?;
            for (entry, source) in visible.by_ref().take(self.batch_size.get()) {
                batch.encode(entry.renderer.as_mut().unwrap(), source)?;
                entry.last_used = self.clock;
            }
            submission = Some(batch.submit()?);
        }
        let pressure = self.reclaim()?;
        Ok(ManagedFrame {
            submission,
            rendered_views: visible_count,
            restored_views,
            pressure,
        })
    }
}
