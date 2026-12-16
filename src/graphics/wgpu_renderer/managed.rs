use super::{GpuBatch, GpuRenderer, GpuResources, RenderOptions, Result, Source, invalid, wgpu};
use crate::resources::HostMemoryPressure;
use std::{collections::HashMap, time::Instant};

/// Stable identifier within one [`ManagedRenderer`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ManagedViewId(u64);

/// Application visibility, independent of terminal session processing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ViewVisibility {
    VisibleFocused,
    VisibleUnfocused,
    Background,
    Hidden,
    Minimized,
    Suspended,
}

impl ViewVisibility {
    pub fn is_visible(self) -> bool {
        matches!(self, Self::VisibleFocused | Self::VisibleUnfocused)
    }
}
/// Retained resource payloads, including cache estimates, not driver residency.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ManagedPressure {
    pub budget_bytes: u64,
    /// Host-configured ceiling before memory-pressure reduction.
    pub configured_budget_bytes: u64,
    pub memory_pressure: HostMemoryPressure,
    pub retained_bytes: u64,
    pub shared_bytes: u64,
    pub total_bytes: u64,
    pub over_budget_bytes: u64,
    pub retained_views: usize,
    pub inactive_views: usize,
    /// Cumulative number of inactive renderer evictions.
    pub evictions: u64,
}

impl ManagedPressure {
    fn update_totals(&mut self) {
        self.total_bytes = self.shared_bytes.saturating_add(self.retained_bytes);
        self.over_budget_bytes = self.total_bytes.saturating_sub(self.budget_bytes);
    }
}

/// The last submission covers all earlier batches on the same queue.
/// No submission exists when no visible input was supplied.
pub struct ManagedFrame {
    pub submission: Option<wgpu::SubmissionIndex>,
    pub rendered_views: usize,
    pub restored_views: usize,
    pub pressure: ManagedPressure,
}

struct Entry {
    id: ManagedViewId,
    options: RenderOptions,
    visibility: ViewVisibility,
    renderer: Option<GpuRenderer>,
    last_used: u64,
}

/// Lazy, visibility-aware terminal GPU rendering on one shared resource pool.
///
/// The caller continues feeding/polling every Session, including suspended views.
/// This type never owns, pauses, or polls sessions. Inactive sources are not read.
/// Focus controls cursor rendering; the caller owns terminal focus reporting.
/// Visible renderers remain resident even when they exceed the budget. Pressure
/// reports that excess instead of repeatedly evicting an actively displayed view.
/// The budget includes estimated CPU cache bytes, not only GPU textures/buffers.
/// Use a dedicated resource pool for meaningful manager-wide accounting.
pub struct ManagedRenderer {
    resources: GpuResources,
    entries: Vec<Entry>,
    budget_bytes: u64,
    memory_pressure: HostMemoryPressure,
    next_id: u64,
    clock: u64,
    evictions: u64,
    trimmed_for_pressure: bool,
    batch_size: std::num::NonZeroUsize,
}

impl ManagedRenderer {
    pub fn new(resources: &GpuResources, budget_bytes: u64) -> Self {
        Self {
            resources: resources.clone(),
            entries: Vec::new(),
            budget_bytes,
            memory_pressure: HostMemoryPressure::Normal,
            next_id: 0,
            clock: 0,
            evictions: 0,
            trimmed_for_pressure: false,
            batch_size: Self::DEFAULT_BATCH_SIZE,
        }
    }

    /// Small batches let GPU execution overlap the preparation of later views.
    pub const DEFAULT_BATCH_SIZE: std::num::NonZeroUsize = std::num::NonZeroUsize::new(2).unwrap();

    /// Limit the number of visible views encoded per queue submission.
    pub fn set_batch_size(&mut self, size: std::num::NonZeroUsize) {
        self.batch_size = size;
    }

    /// Register a view without allocating a renderer or reading its session.
    pub fn insert(&mut self, options: RenderOptions, visibility: ViewVisibility) -> ManagedViewId {
        let id = ManagedViewId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("managed view identifiers exhausted");
        self.entries.push(Entry {
            id,
            options,
            visibility,
            renderer: None,
            last_used: 0,
        });
        id
    }

    pub fn remove(&mut self, id: ManagedViewId) -> bool {
        if let Ok(index) = self.entries.binary_search_by_key(&id, |entry| entry.id) {
            self.entries.remove(index);
            true
        } else {
            false
        }
    }

    pub fn visibility(&self, id: ManagedViewId) -> Option<ViewVisibility> {
        let index = self
            .entries
            .binary_search_by_key(&id, |entry| entry.id)
            .ok()?;
        Some(self.entries[index].visibility)
    }

    /// A native texture remains available while an inactive renderer is retained.
    pub fn renderer(&self, id: ManagedViewId) -> Option<&GpuRenderer> {
        let index = self
            .entries
            .binary_search_by_key(&id, |entry| entry.id)
            .ok()?;
        self.entries[index].renderer.as_ref()
    }

    pub fn set_visibility(
        &mut self,
        id: ManagedViewId,
        visibility: ViewVisibility,
    ) -> Result<ManagedPressure> {
        let index = self
            .entries
            .binary_search_by_key(&id, |entry| entry.id)
            .map_err(|_| invalid("unknown managed view"))?;
        let entry = &mut self.entries[index];
        if visibility.is_visible() && !entry.visibility.is_visible() {
            // The session may have changed or resized while no frames were read.
            if let Some(renderer) = &mut entry.renderer {
                // Rebuild rows on resume, but keep the last pixels during a hold.
                renderer.scene.invalidate();
            }
        }
        entry.visibility = visibility;
        if let Some(renderer) = &mut entry.renderer {
            renderer.set_focused(visibility == ViewVisibility::VisibleFocused);
            renderer.set_cursor_visible(visibility.is_visible());
        }
        self.reclaim()
    }

    /// Earliest render wake among retained views, including output-hold expiry.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.entries
            .iter()
            .filter_map(|entry| entry.renderer.as_ref()?.next_deadline())
            .min()
    }

    pub fn set_budget(&mut self, budget_bytes: u64) -> Result<ManagedPressure> {
        self.resources.ensure_unbatched()?;
        self.budget_bytes = budget_bytes;
        self.trimmed_for_pressure = false;
        self.reclaim()
    }

    /// Apply the host's memory-pressure event without sampling or polling.
    /// Visible output stays resident; inactive views and caches reclaim first.
    pub fn set_memory_pressure(&mut self, pressure: HostMemoryPressure) -> Result<ManagedPressure> {
        self.resources.ensure_unbatched()?;
        if self.memory_pressure != pressure {
            if let Some(error) = self.resources.device_loss() {
                return Err(error);
            }
            self.memory_pressure = pressure;
            self.trimmed_for_pressure = false;
            if pressure == HostMemoryPressure::Critical {
                for entry in &mut self.entries {
                    if !entry.visibility.is_visible() && entry.renderer.take().is_some() {
                        self.evictions = self.evictions.saturating_add(1);
                    }
                }
            }
            if pressure != HostMemoryPressure::Normal {
                for entry in &mut self.entries {
                    if let Some(renderer) = &mut entry.renderer {
                        renderer.trim_caches()?;
                    }
                }
                self.resources.trim_caches()?;
                self.trimmed_for_pressure = true;
            }
        }
        self.reclaim()
    }

    fn reclaim(&mut self) -> Result<ManagedPressure> {
        let mut pressure = self.evict_inactive(self.pressure());
        if pressure.over_budget_bytes != 0 && !self.trimmed_for_pressure {
            self.resources.trim_caches()?;
            pressure = self.pressure();
            self.trimmed_for_pressure = pressure.over_budget_bytes != 0;
        }
        Ok(pressure)
    }

    /// Replace a lost device pool. View identities and visibility stay valid.
    /// Retained views redraw from their next source; inactive views remain lazy.
    pub async fn recover(&mut self, resources: &GpuResources) -> Result<()> {
        self.resources.ensure_unbatched()?;
        resources.ensure_unbatched()?;
        if let Some(error) = resources.device_loss() {
            return Err(error);
        }
        let mut replacements = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            if let Some(renderer) = &entry.renderer {
                replacements.push((index, renderer.recovery_renderer(resources).await?));
            }
        }
        for (index, mut renderer) in replacements {
            let old = self.entries[index].renderer.as_mut().unwrap();
            renderer.take_scene_from(old);
            self.entries[index].renderer = Some(renderer);
        }
        self.resources = resources.clone();
        self.trimmed_for_pressure = false;
        self.reclaim()?;
        Ok(())
    }

    pub fn pressure(&self) -> ManagedPressure {
        let shared_bytes = self.resources.memory_usage().total_bytes();
        let mut pressure = ManagedPressure {
            budget_bytes: self.memory_pressure.scale(self.budget_bytes),
            configured_budget_bytes: self.budget_bytes,
            memory_pressure: self.memory_pressure,
            shared_bytes,
            evictions: self.evictions,
            ..Default::default()
        };
        for entry in &self.entries {
            if let Some(renderer) = &entry.renderer {
                pressure.retained_views += 1;
                pressure.inactive_views += usize::from(!entry.visibility.is_visible());
                pressure.retained_bytes = pressure
                    .retained_bytes
                    .saturating_add(renderer.memory_usage().total_bytes());
            }
        }
        pressure.update_totals();
        pressure
    }

    fn evict_inactive(&mut self, mut pressure: ManagedPressure) -> ManagedPressure {
        if pressure.over_budget_bytes != 0 {
            let mut candidates: Vec<_> = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| !entry.visibility.is_visible() && entry.renderer.is_some())
                .map(|(index, entry)| (entry.last_used, entry.id, index))
                .collect();
            candidates.sort_unstable();
            for (_, _, index) in candidates {
                if pressure.over_budget_bytes == 0 {
                    break;
                }
                let renderer = self.entries[index].renderer.take().unwrap();
                pressure.retained_bytes -= renderer.memory_usage().total_bytes();
                drop(renderer);
                pressure.retained_views -= 1;
                pressure.inactive_views -= 1;
                self.evictions = self.evictions.saturating_add(1);
                pressure.evictions = self.evictions;
                // Dropping the final group user releases its atlas as well.
                pressure.shared_bytes = self.resources.memory_usage().total_bytes();
                pressure.update_totals();
            }
        }
        if pressure.over_budget_bytes == 0 {
            self.trimmed_for_pressure = false;
        }
        pressure
    }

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
        // Keyed inputs let callers use sessions in any order while the batch holds
        // disjoint renderer borrows until submission.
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

#[cfg(test)]
mod tests {
    use super::super::Readback;
    use super::*;
    use crate::{Session, SessionOptions};

    #[test]
    fn pressure_churn_bounds_retained_resources_and_recovers_device() -> Result<()> {
        let (device, queue) = device()?;
        let resources = GpuResources::new(&device, &queue);
        let options = RenderOptions {
            show_cursor: false,
            ..Default::default()
        };
        let mut managed = ManagedRenderer::new(&resources, u64::MAX);
        let anchor = managed.insert(options.clone(), ViewVisibility::VisibleFocused);
        let transient = managed.insert(options, ViewVisibility::VisibleUnfocused);
        let mut first = session()?;
        let mut second = session()?;
        first.feed(b"stable")?;
        managed.render([(anchor, Source::from(&mut first))])?;
        let baseline = managed.pressure().total_bytes;
        managed.set_budget(baseline)?;
        for generation in 0..64 {
            managed.set_visibility(transient, ViewVisibility::VisibleUnfocused)?;
            second.feed(format!("\r\x1b[2K{generation:08}").as_bytes())?;
            managed.render([(transient, Source::from(&mut second))])?;
            assert!(std::rc::Rc::ptr_eq(
                &managed.renderer(anchor).unwrap().text_group,
                &managed.renderer(transient).unwrap().text_group,
            ));
            let pressure = managed.set_visibility(transient, ViewVisibility::Hidden)?;
            assert_eq!(pressure.retained_views, 1);
            assert_eq!(pressure.inactive_views, 0);
            assert!(pressure.total_bytes <= baseline + 512 * 1024);
            assert_eq!(resources.0.borrow().text_groups.len(), 1);
        }
        let expected = pixels(managed.renderer(anchor).unwrap())?;
        resources
            .device_loss_notifier()
            .notify(wgpu::DeviceLostReason::Unknown, "test loss");
        assert!(
            managed
                .render([(anchor, Source::from(&mut first))])
                .is_err()
        );
        let (replacement_device, replacement_queue) = self::device()?;
        device.destroy();
        let replacement = GpuResources::new(&replacement_device, &replacement_queue);
        pollster::block_on(managed.recover(&replacement))?;
        managed.render([(anchor, Source::from(&mut first))])?;
        assert_eq!(pixels(managed.renderer(anchor).unwrap())?, expected);
        managed.set_visibility(anchor, ViewVisibility::Hidden)?;
        let pressure = managed.set_budget(0)?;
        assert_eq!(pressure.total_bytes, 0);
        assert!(replacement.0.borrow().text_groups.is_empty());
        assert!(resources.0.borrow().text_groups.is_empty());
        Ok(())
    }

    fn device() -> Result<(wgpu::Device, wgpu::Queue)> {
        pollster::block_on(async {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::VULKAN,
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            });
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    force_fallback_adapter: false,
                    ..Default::default()
                })
                .await
                .map_err(super::super::gpu_error)?;
            assert_ne!(adapter.get_info().device_type, wgpu::DeviceType::Cpu);
            adapter
                .request_device(&GpuResources::recommended_device_descriptor())
                .await
                .map_err(super::super::gpu_error)
        })
    }

    fn session() -> Result<Session> {
        Session::replay(SessionOptions {
            columns: 8,
            rows: 2,
            shell_integration: false,
            ..Default::default()
        })
    }

    fn pixels(renderer: &GpuRenderer) -> Result<Vec<u8>> {
        let texture = renderer.native_texture();
        Readback::new(renderer.device(), texture.width(), texture.height())?.read(
            renderer.device(),
            renderer.queue(),
            texture,
        )
    }

    #[test]
    fn inactive_views_skip_gpu_and_resume_with_current_terminal() -> Result<()> {
        let (device, queue) = device()?;
        let resources = GpuResources::new(&device, &queue);
        let mut managed = ManagedRenderer::new(&resources, u64::MAX);
        let options = RenderOptions {
            show_cursor: false,
            ..Default::default()
        };
        let id = managed.insert(options.clone(), ViewVisibility::VisibleFocused);
        let mut session = session()?;
        session.feed(b"\x1b[41m\x1b[2JOLD")?;
        managed.render([(id, Source::from(&mut session))])?;
        for state in [
            ViewVisibility::Background,
            ViewVisibility::Hidden,
            ViewVisibility::Minimized,
            ViewVisibility::Suspended,
        ] {
            let before = pixels(managed.renderer(id).unwrap())?;
            managed.set_visibility(id, state)?;
            session.resize(11, 3, 8, 16)?;
            session.feed(b"\x1b[42m\x1b[2J\x1b[HNEW")?;
            let skipped = managed.render([(id, Source::from(&mut session))])?;
            assert!(skipped.submission.is_none());
            assert_eq!(skipped.rendered_views, 0);
            assert_eq!(pixels(managed.renderer(id).unwrap())?, before);
            managed.set_visibility(id, ViewVisibility::VisibleUnfocused)?;
            let resumed = managed.render([(id, Source::from(&mut session))])?;
            assert_eq!(resumed.rendered_views, 1);
            assert_eq!(resumed.restored_views, 0);
            let mut reference = resources.renderer(options.clone())?;
            reference.render(&mut session)?;
            assert_eq!(pixels(managed.renderer(id).unwrap())?, pixels(&reference)?);
            // Make the next hidden transition contain a different latest frame.
            session.feed(b"\x1b[44m\x1b[2J\x1b[HOLD")?;
            managed.render([(id, Source::from(&mut session))])?;
        }
        managed.set_visibility(id, ViewVisibility::Suspended)?;
        let pressure = managed.set_budget(0)?;
        assert_eq!(pressure.retained_views, 0);
        assert!(managed.renderer(id).is_none());
        session.resize(5, 2, 8, 16)?;
        session.feed(b"\x1b[45m\x1b[2J\x1b[HRESTORED")?;
        let skipped = managed.render([(id, Source::from(&mut session))])?;
        assert!(skipped.submission.is_none());
        managed.set_visibility(id, ViewVisibility::VisibleFocused)?;
        let restored = managed.render([(id, Source::from(&mut session))])?;
        assert_eq!(restored.restored_views, 1);
        assert!(restored.pressure.over_budget_bytes > 0);
        let mut reference = resources.renderer(options)?;
        reference.render(&mut session)?;
        assert_eq!(pixels(managed.renderer(id).unwrap())?, pixels(&reference)?);
        Ok(())
    }

    #[test]
    fn budget_evicts_oldest_inactive_renderer_and_preserves_visible_texture() -> Result<()> {
        let (device, queue) = device()?;
        let resources = GpuResources::new(&device, &queue);
        let mut managed = ManagedRenderer::new(&resources, u64::MAX);
        let mut sessions = [session()?, session()?, session()?];
        let ids = std::array::from_fn::<_, 3, _>(|_| {
            managed.insert(RenderOptions::default(), ViewVisibility::VisibleFocused)
        });
        for session in &mut sessions {
            session.feed(
                b"\x1b[41m\x1b[2J\x1b_Ga=T,f=32,s=1,v=1,c=2,r=1,z=1,i=7,q=2;/wAA/w==\x1b\\",
            )?;
        }
        managed.render(ids.into_iter().zip(sessions.iter_mut().map(Source::from)))?;
        // View zero is newer than view one. View two remains visible.
        managed.render([(ids[0], Source::from(&mut sessions[0]))])?;
        managed.set_visibility(ids[0], ViewVisibility::Hidden)?;
        managed.set_visibility(ids[1], ViewVisibility::Background)?;
        let before = managed.pressure();
        let oldest_bytes = managed
            .renderer(ids[1])
            .unwrap()
            .memory_usage()
            .total_bytes();
        assert!(oldest_bytes > 0);
        let pressure = managed.set_budget(before.total_bytes - oldest_bytes)?;
        assert!(managed.renderer(ids[1]).is_none());
        assert!(managed.renderer(ids[0]).is_some());
        assert!(managed.renderer(ids[2]).is_some());
        assert_eq!(pressure.evictions, 1);
        assert_eq!(pressure.over_budget_bytes, 0);
        assert!(pressure.retained_bytes < before.retained_bytes);
        let visible_pixels = pixels(managed.renderer(ids[2]).unwrap())?;
        let pressure = managed.set_budget(0)?;
        assert!(managed.renderer(ids[0]).is_none());
        assert_eq!(pressure.retained_views, 1);
        assert!(pressure.over_budget_bytes > 0);
        assert_eq!(pixels(managed.renderer(ids[2]).unwrap())?, visible_pixels);
        managed.set_visibility(ids[2], ViewVisibility::Minimized)?;
        assert_eq!(managed.pressure().retained_views, 0);
        assert_eq!(managed.pressure().evictions, 3);
        managed.set_budget(u64::MAX)?;
        managed.set_visibility(ids[1], ViewVisibility::VisibleUnfocused)?;
        sessions[1].feed(b"\x1b_Ga=d,d=A,q=2\x1b\\\x1b[42m\x1b[2J\x1b[Hlatest")?;
        assert_eq!(
            managed
                .render([(ids[1], Source::from(&mut sessions[1]))])?
                .restored_views,
            1
        );
        let mut reference = resources.renderer(RenderOptions::default())?;
        reference.set_focused(false);
        reference.render(&mut sessions[1])?;
        assert_eq!(
            pixels(managed.renderer(ids[1]).unwrap())?,
            pixels(&reference)?
        );
        Ok(())
    }
}
