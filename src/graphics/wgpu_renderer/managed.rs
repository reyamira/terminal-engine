use super::{GpuRenderer, GpuResources, RenderOptions, Result, invalid, wgpu};
use crate::resources::HostMemoryPressure;
use std::{
    cell::Cell,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};
use web_time::Instant;

mod presentation;

/// Stable identifier. Identifiers from other managers are always rejected.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ManagedViewId(u64);

impl ManagedViewId {
    fn next() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        Self(
            NEXT_ID
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .expect("managed view identifiers exhausted"),
        )
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Allocation {
    bytes: u64,
    views: usize,
}

impl Allocation {
    fn others(allocations: &[std::rc::Weak<Cell<Self>>], owner: &Rc<Cell<Self>>) -> Self {
        let mut total = Self::default();
        for allocation in allocations {
            if allocation.as_ptr() != Rc::as_ptr(owner)
                && let Some(allocation) = allocation.upgrade()
            {
                let allocation = allocation.get();
                total.bytes = total.bytes.saturating_add(allocation.bytes);
                total.views = total.views.saturating_add(allocation.views);
            }
        }
        total
    }
}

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
    /// Allocations retained by other managers using this resource pool.
    /// Their owners must service memory-pressure events to reclaim them.
    pub other_retained_bytes: u64,
    pub other_retained_views: usize,
    pub total_bytes: u64,
    pub over_budget_bytes: u64,
    pub retained_views: usize,
    pub inactive_views: usize,
    /// Cumulative number of inactive renderer evictions.
    pub evictions: u64,
}

impl ManagedPressure {
    fn update_totals(&mut self) {
        self.total_bytes = self
            .shared_bytes
            .saturating_add(self.retained_bytes)
            .saturating_add(self.other_retained_bytes);
        self.over_budget_bytes = self.total_bytes.saturating_sub(self.budget_bytes);
    }
}

/// The last submission covers all earlier batches on the same queue.
/// The index is absent when no visible input was supplied, submission did not start,
/// or the backend cannot provide one.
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
/// Managers sharing a resource pool include each other's retained allocations.
/// Each manager reclaims only its own inactive views. Service host pressure
/// events on every manager; this type creates no polling or background work.
/// Unmanaged renderers are not included in manager-local allocation accounting.
pub struct ManagedRenderer {
    resources: GpuResources,
    entries: Vec<Entry>,
    budget_bytes: u64,
    memory_pressure: HostMemoryPressure,
    allocation: Rc<Cell<Allocation>>,
    clock: u64,
    evictions: u64,
    trimmed_for_pressure: bool,
    batch_size: std::num::NonZeroUsize,
}

impl ManagedRenderer {
    pub fn new(resources: &GpuResources, budget_bytes: u64) -> Self {
        let allocation = Self::register_allocation(resources);
        Self {
            resources: resources.clone(),
            entries: Vec::new(),
            budget_bytes,
            memory_pressure: HostMemoryPressure::Normal,
            allocation,
            clock: 0,
            evictions: 0,
            trimmed_for_pressure: false,
            batch_size: Self::DEFAULT_BATCH_SIZE,
        }
    }

    fn register_allocation(resources: &GpuResources) -> Rc<Cell<Allocation>> {
        let allocation = Rc::new(Cell::new(Allocation::default()));
        let mut shared = resources.0.borrow_mut();
        shared
            .managed_allocations
            .retain(|allocation| allocation.strong_count() != 0);
        shared.managed_allocations.push(Rc::downgrade(&allocation));
        allocation
    }

    /// Small batches let GPU execution overlap the preparation of later views.
    pub const DEFAULT_BATCH_SIZE: std::num::NonZeroUsize = std::num::NonZeroUsize::new(2).unwrap();

    /// Limit the number of visible views encoded per queue submission.
    pub fn set_batch_size(&mut self, size: std::num::NonZeroUsize) {
        self.batch_size = size;
    }

    /// Register a view without allocating a renderer or reading its session.
    pub fn insert(&mut self, options: RenderOptions, visibility: ViewVisibility) -> ManagedViewId {
        let id = ManagedViewId::next();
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
            self.pressure();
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
        self.resources.ensure_unbatched()?;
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
        if self.budget_bytes != budget_bytes {
            self.budget_bytes = budget_bytes;
            self.trimmed_for_pressure = false;
        }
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
        }
        self.reclaim()
    }

    /// Release inactive views immediately, independently of the byte budget.
    /// The next visible source restores a complete renderer lazily.
    pub fn evict_inactive(&mut self) -> Result<ManagedPressure> {
        self.resources.ensure_unbatched()?;
        for entry in &mut self.entries {
            if !entry.visibility.is_visible() && entry.renderer.take().is_some() {
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        self.reclaim()
    }

    /// Reclaim after a shared-pool or host memory-pressure event.
    /// Cached resources reclaim before inactive output textures are evicted.
    /// Visible output remains available even when the pool exceeds its budget.
    pub fn reclaim(&mut self) -> Result<ManagedPressure> {
        self.resources.ensure_unbatched()?;
        let result = self.reclaim_inner();
        // Publish partial changes too if a device-loss callback interrupted trim.
        let pressure = self.pressure();
        result.map(|()| pressure)
    }

    fn reclaim_inner(&mut self) -> Result<()> {
        if self.memory_pressure == HostMemoryPressure::Critical {
            for entry in &mut self.entries {
                if !entry.visibility.is_visible() && entry.renderer.take().is_some() {
                    self.evictions = self.evictions.saturating_add(1);
                }
            }
        }
        let pressure = self.pressure();
        let host_pressure = self.memory_pressure != HostMemoryPressure::Normal;
        let should_trim =
            !self.trimmed_for_pressure && (host_pressure || pressure.over_budget_bytes != 0);
        if should_trim {
            for entry in &mut self.entries {
                if (host_pressure || !entry.visibility.is_visible())
                    && let Some(renderer) = &mut entry.renderer
                {
                    renderer.trim_caches()?;
                }
            }
            self.resources.trim_caches()?;
        }
        let mut pressure = self.evict_to_budget(self.pressure());
        if pressure.over_budget_bytes != 0 && !host_pressure && should_trim {
            for entry in &mut self.entries {
                if let Some(renderer) = &mut entry.renderer {
                    renderer.trim_caches()?;
                }
            }
            pressure = self.pressure();
        }
        self.trimmed_for_pressure = host_pressure || pressure.over_budget_bytes != 0;
        Ok(())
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
        self.allocation = Self::register_allocation(resources);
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
        self.allocation.set(Allocation {
            bytes: pressure.retained_bytes,
            views: pressure.retained_views,
        });
        let others = Allocation::others(
            &self.resources.0.borrow().managed_allocations,
            &self.allocation,
        );
        pressure.other_retained_bytes = others.bytes;
        pressure.other_retained_views = others.views;
        pressure.update_totals();
        pressure
    }

    fn evict_to_budget(&mut self, mut pressure: ManagedPressure) -> ManagedPressure {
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
        pressure
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Readback, Source};
    use super::*;
    use crate::{Session, SessionOptions};

    #[test]
    fn shared_allocation_accounting_ignores_owner_and_released_views() {
        let owner = Rc::new(Cell::new(Allocation {
            bytes: 40,
            views: 2,
        }));
        let other = Rc::new(Cell::new(Allocation {
            bytes: 60,
            views: 3,
        }));
        let released = Rc::new(Cell::new(Allocation {
            bytes: 90,
            views: 4,
        }));
        let allocations = [
            Rc::downgrade(&owner),
            Rc::downgrade(&other),
            Rc::downgrade(&released),
        ];
        drop(released);
        let total = Allocation::others(&allocations, &owner);
        assert_eq!((total.bytes, total.views), (60, 3));
        other.set(Allocation {
            bytes: 20,
            views: 1,
        });
        let total = Allocation::others(&allocations, &owner);
        assert_eq!((total.bytes, total.views), (20, 1));
        drop(other);
        let total = Allocation::others(&allocations, &owner);
        assert_eq!((total.bytes, total.views), (0, 0));
    }

    #[test]
    fn shared_pressure_saturates_instead_of_wrapping_under_budget() {
        let mut pressure = ManagedPressure {
            budget_bytes: 100,
            shared_bytes: u64::MAX - 10,
            retained_bytes: 5,
            other_retained_bytes: 20,
            ..Default::default()
        };
        pressure.update_totals();
        assert_eq!(pressure.total_bytes, u64::MAX);
        assert_eq!(pressure.over_budget_bytes, u64::MAX - 100);
    }

    #[test]
    fn shared_pool_accounts_independent_managers_and_rejects_foreign_handles() -> Result<()> {
        let (device, queue) = device()?;
        let resources = GpuResources::new(&device, &queue);
        let mut first = ManagedRenderer::new(&resources, u64::MAX);
        let mut second = ManagedRenderer::new(&resources, u64::MAX);
        let options = RenderOptions {
            show_cursor: false,
            ..Default::default()
        };
        let first_id = first.insert(options.clone(), ViewVisibility::VisibleFocused);
        let second_id = second.insert(options, ViewVisibility::VisibleFocused);
        let mut first_session = session()?;
        let mut second_session = session()?;
        first_session.feed(b"first")?;
        second_session.feed(b"second")?;
        first.render([(first_id, Source::from(&mut first_session))])?;
        second.render([(second_id, Source::from(&mut second_session))])?;
        let first_pressure = first.pressure();
        let second_pressure = second.pressure();
        assert_eq!(
            first_pressure.other_retained_bytes,
            second_pressure.retained_bytes
        );
        assert_eq!(first_pressure.other_retained_views, 1);
        assert_eq!(first_pressure.total_bytes, second_pressure.total_bytes);
        assert!(first.renderer(second_id).is_none());
        assert!(!first.remove(second_id));
        assert!(
            first
                .set_visibility(second_id, ViewVisibility::Hidden)
                .is_err()
        );
        assert!(
            first
                .render([(second_id, Source::from(&mut second_session))])
                .is_err()
        );

        first.set_visibility(first_id, ViewVisibility::Hidden)?;
        first.entries[0].renderer.as_mut().unwrap().trim_caches()?;
        second.entries[0].renderer.as_mut().unwrap().trim_caches()?;
        resources.trim_caches()?;
        let second_bytes = second.pressure().retained_bytes;
        let shared_bytes = resources.memory_usage().total_bytes();
        let pressure = first.set_budget(second_bytes + shared_bytes)?;
        assert_eq!(pressure.retained_views, 0);
        assert_eq!(pressure.other_retained_views, 1);
        assert_eq!(pressure.over_budget_bytes, 0);
        assert!(second.renderer(second_id).is_some());

        second.set_memory_pressure(HostMemoryPressure::Critical)?;
        let pressure = second.set_visibility(second_id, ViewVisibility::Hidden)?;
        assert_eq!(pressure.retained_views, 0);
        assert_eq!(pressure.total_bytes, 0);
        drop(second);
        assert_eq!(first.pressure().other_retained_views, 0);
        first.remove(first_id);
        let replacement = first.insert(RenderOptions::default(), ViewVisibility::Hidden);
        assert_ne!(first_id, replacement);
        assert!(
            first
                .set_visibility(first_id, ViewVisibility::VisibleFocused)
                .is_err()
        );
        Ok(())
    }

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
        for entry in &mut managed.entries {
            entry.renderer.as_mut().unwrap().trim_caches()?;
        }
        resources.trim_caches()?;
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
