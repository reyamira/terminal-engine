//! Owner-thread Ghostty producer. No window, Rune, socket, or consumer GPU state.
use crate::{
    EglDevice, GpuDmabufLease, GpuDmabufPool, GpuDmabufStats, GpuFontOptions, GpuPendingDmabuf,
    GpuRenderer, Result, Session,
};
use std::{
    collections::{BTreeMap, VecDeque},
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
    sync::Arc,
};

#[derive(Clone, Copy, Debug)]
pub struct ExportOptions {
    pub concurrency: u32,
    pub byte_budget: u64,
}
impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            concurrency: 2,
            byte_budget: u64::MAX,
        }
    }
}

struct Pending {
    sequence: u64,
    revision: u64,
    frame: GpuPendingDmabuf,
    view: Arc<FrameView>,
}
pub struct FrameView {
    pub revision: u64,
    pub info: crate::SessionInfo,
    pub caret: Option<crate::GpuImeRect>,
    pub font: GpuFontOptions,
    pub clipboard_read: bool,
    pub clipboard_write: bool,
}
struct Pool {
    storage: GpuDmabufPool,
    pending: VecDeque<Pending>,
    leases: BTreeMap<u64, GpuDmabufLease>,
    retry: bool,
    visible: bool,
    retired: bool,
    consumer_limit: u32,
}

pub struct ReadyFrame {
    pub generation: u64,
    pub sequence: u64,
    pub revision: u64,
    pub fd: std::os::fd::OwnedFd,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub view: Arc<FrameView>,
}
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct PoolState {
    pub generation: u64,
    pub retired: bool,
    pub visible: bool,
    pub pending: usize,
    pub inflight: usize,
    pub retry_latest: bool,
}

/// One canonical renderer, separate export storage for each attachment generation.
/// Retire storage before dropping uncertain consumer guards, including on EOF.
pub struct GpuProducer {
    pools: BTreeMap<u64, Pool>,
    renderer: GpuRenderer,
    device: Option<EglDevice>,
    node: String,
    node_device: u64,
    options: ExportOptions,
    sequence: u64,
    latest_view: Option<Arc<FrameView>>,
    view_revision: u64,
    retirements: u64,
}
impl GpuProducer {
    pub fn new(node: &str, font: &GpuFontOptions, options: ExportOptions) -> Result<Self> {
        if options.concurrency == 0 || options.byte_budget == 0 {
            return Err("export concurrency and byte budget must be positive".into());
        }
        options
            .concurrency
            .checked_add(2)
            .ok_or("export slot representation exhausted")?;
        let metadata = std::fs::metadata(node).map_err(|e| e.to_string())?;
        if !metadata.file_type().is_char_device() {
            return Err("render node must be a character device".into());
        }
        let device = EglDevice::new(node)?;
        // SAFETY: This object closes pools and renderer before its EGL device.
        let renderer =
            unsafe { GpuRenderer::from_egl(&font.family, font.points, device.handles())? };
        let mut owner = Self {
            pools: BTreeMap::new(),
            renderer,
            device: Some(device),
            node: node.into(),
            node_device: metadata.rdev(),
            options,
            sequence: 0,
            latest_view: None,
            view_revision: 1,
            retirements: 0,
        };
        owner.renderer.set_font(font)?;
        let graphics = owner.renderer.graphics_info()?;
        if ["llvmpipe", "softpipe", "swrast", "software"]
            .iter()
            .any(|word| graphics.to_ascii_lowercase().contains(word))
        {
            return Err(format!("hardware OpenGL required: {graphics}"));
        }
        owner.renderer.set_visible(false);
        Ok(owner)
    }
    pub fn renderer(&self) -> &GpuRenderer {
        &self.renderer
    }
    pub fn renderer_mut(&mut self) -> &mut GpuRenderer {
        &mut self.renderer
    }
    pub fn node_device(&self) -> u64 {
        self.node_device
    }
    pub fn max_size(&self) -> Result<(u32, u32)> {
        let limits = self.renderer.render_limits()?;
        Ok((
            limits.texture_size.min(limits.viewport_width),
            limits.texture_size.min(limits.viewport_height),
        ))
    }
    pub fn attach(&mut self, generation: u64, visible: bool) -> Result<()> {
        if self.pools.contains_key(&generation) {
            return Err("attachment pool generation already exists".into());
        }
        // Failed native retirement retains ownership and blocks allocation churn.
        if self.pools.values().any(|pool| pool.retired) {
            return Err("export suspended: native pool retirement failed".into());
        }
        let storage = GpuDmabufPool::new(
            &self.renderer,
            &self.node,
            self.options.concurrency + 2,
            self.options.byte_budget,
        )?;
        self.pools.insert(
            generation,
            Pool {
                storage,
                pending: VecDeque::new(),
                leases: BTreeMap::new(),
                retry: self.latest_view.is_some(),
                visible,
                retired: false,
                consumer_limit: u32::MAX,
            },
        );
        self.refresh_visibility();
        Ok(())
    }
    pub fn set_consumer_limit(&mut self, generation: u64, limit: u32) -> Result<()> {
        if limit == 0 {
            return Err("consumer texture limit must be positive".into());
        }
        self.pools
            .get_mut(&generation)
            .ok_or("unknown pool generation")?
            .consumer_limit = limit;
        Ok(())
    }
    pub fn set_visible(&mut self, generation: u64, visible: bool) -> Result<()> {
        let pool = self
            .pools
            .get_mut(&generation)
            .ok_or("unknown pool generation")?;
        if visible && !pool.visible {
            pool.retry = self.latest_view.is_some();
        }
        pool.visible = visible;
        self.refresh_visibility();
        Ok(())
    }
    fn refresh_visibility(&mut self) {
        self.renderer
            .set_visible(self.pools.values().any(|p| p.visible && !p.retired));
    }
    pub fn retire(&mut self, generation: u64) -> Result<()> {
        self.retire_storage(generation, GpuDmabufPool::close)
    }
    fn retire_storage(
        &mut self,
        generation: u64,
        close: impl FnOnce(&mut GpuDmabufPool) -> Result<()>,
    ) -> Result<()> {
        let result = if let Some(pool) = self.pools.get_mut(&generation) {
            pool.retired = true;
            pool.visible = false;
            // Stop writes before dropping any uncertain consumer guard.
            close(&mut pool.storage)
        } else {
            Ok(())
        };
        self.refresh_visibility();
        result?;
        if self.pools.remove(&generation).is_some() {
            self.retirements += 1;
        }
        Ok(())
    }
    pub fn release(&mut self, generation: u64, sequence: u64) -> Result<()> {
        if let Some(pool) = self.pools.get_mut(&generation).filter(|p| !p.retired) {
            pool.leases
                .remove(&sequence)
                .ok_or("unknown frame release")?;
        }
        Ok(())
    }
    pub fn stats(&self, generation: u64) -> Option<GpuDmabufStats> {
        self.pools.get(&generation).map(|pool| pool.storage.stats())
    }
    pub fn refresh(&mut self, generation: u64) -> Result<()> {
        let pool = self
            .pools
            .get_mut(&generation)
            .filter(|pool| !pool.retired)
            .ok_or("unknown live pool generation")?;
        pool.retry = self.latest_view.is_some();
        Ok(())
    }
    pub fn pool_state(&self, generation: u64) -> Option<PoolState> {
        self.pools.get(&generation).map(|p| PoolState {
            generation,
            retired: p.retired,
            visible: p.visible,
            pending: p.pending.len(),
            inflight: p.leases.len(),
            retry_latest: p.retry,
        })
    }
    pub fn visible(&self) -> bool {
        self.pools.values().any(|p| p.visible && !p.retired)
    }
    pub fn view_revision(&self) -> u64 {
        self.view_revision
    }
    pub fn retirements(&self) -> u64 {
        self.retirements
    }
    pub fn pool_states(&self) -> impl Iterator<Item = PoolState> + '_ {
        self.pools
            .keys()
            .map(|generation| self.pool_state(*generation).expect("registered pool"))
    }
    pub fn completion_fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.pools
            .values()
            .filter(|pool| !pool.retired)
            .filter_map(|pool| {
                pool.pending
                    .front()
                    .map(|pending| pending.frame.completion_fd().as_raw_fd())
            })
    }
    pub fn update(&mut self, session: &mut Session, view_revision: u64) -> Result<Vec<ReadyFrame>> {
        self.view_revision = view_revision;
        // Hidden rendering still services native synchronized-output expiry.
        let rendered = match session.render_gpu(&mut self.renderer)? {
            Some(frame) => {
                frame.release()?;
                true
            }
            None => false,
        };
        if rendered {
            let caret = session.gpu_ime_rect(&mut self.renderer)?;
            let info = session.info();
            self.latest_view = Some(Arc::new(FrameView {
                revision: view_revision,
                info,
                caret,
                font: self.renderer.font_options().clone(),
                clipboard_read: session.clipboard_read_enabled(),
                clipboard_write: session.clipboard_write_enabled(),
            }));
            for pool in self.pools.values_mut().filter(|p| !p.retired) {
                pool.retry = true;
            }
        }
        let mut ready = Vec::new();
        for (&generation, pool) in &mut self.pools {
            if pool.retired {
                continue;
            }
            while let Some((pending, lease)) =
                pop_ready_front(&mut pool.pending, |pending| pending.frame.try_complete())?
            {
                ready.push(ReadyFrame {
                    generation,
                    sequence: pending.sequence,
                    revision: pending.revision,
                    fd: lease.fd().try_clone_to_owned().map_err(|e| e.to_string())?,
                    width: lease.width,
                    height: lease.height,
                    stride: lease.stride,
                    offset: lease.offset,
                    fourcc: lease.fourcc,
                    modifier: lease.modifier,
                    view: pending.view,
                });
                pool.leases.insert(pending.sequence, lease);
            }
            let fits = self.latest_view.as_ref().is_some_and(|view| {
                view.info.columns * view.info.cell_width <= pool.consumer_limit
                    && view.info.rows * view.info.cell_height <= pool.consumer_limit
            });
            if pool.visible
                && pool.retry
                && fits
                && pool.pending.len() < self.options.concurrency as usize
            {
                if let Some(mut frame) = self.renderer.lease_latest()? {
                    let pending = frame.export_pooled_dmabuf(&mut pool.storage)?;
                    frame.release()?;
                    if let Some(frame) = pending {
                        self.sequence = self
                            .sequence
                            .checked_add(1)
                            .ok_or("export sequence exhausted")?;
                        let view = self
                            .latest_view
                            .as_ref()
                            .expect("leased source has metadata")
                            .clone();
                        let revision = view.info.revision;
                        pool.pending.push_back(Pending {
                            sequence: self.sequence,
                            revision,
                            frame,
                            view,
                        });
                        pool.retry = false;
                    }
                }
            }
        }
        Ok(ready)
    }
    pub fn close(&mut self) -> Result<()> {
        for pool in self.pools.values_mut() {
            pool.retired = true;
            pool.storage.close()?;
        }
        self.pools.clear();
        self.renderer.close()?;
        if let Some(device) = &mut self.device {
            device.close()?;
        }
        Ok(())
    }
}
impl Drop for GpuProducer {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("GPU producer cleanup failed: {error}");
            // Native Drop may retry. Never destroy the borrowed display underneath it.
            if let Some(device) = self.device.take() {
                std::mem::forget(device);
            }
        }
    }
}

/// Harvest only the ready prefix. A later fence must not overtake an earlier
/// frame when readiness changes between polls or across producer updates.
fn pop_ready_front<T, C>(
    pending: &mut VecDeque<T>,
    complete: impl FnOnce(&mut T) -> Result<Option<C>>,
) -> Result<Option<(T, C)>> {
    let Some(front) = pending.front_mut() else {
        return Ok(None);
    };
    let Some(completion) = complete(front)? else {
        return Ok(None);
    };
    Ok(Some((
        pending.pop_front().expect("completed queue front"),
        completion,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_prefix_preserves_three_ready_frames_in_order() -> Result<()> {
        let mut pending = VecDeque::from([(1, true), (2, true), (3, true)]);
        let mut emitted = Vec::new();
        while let Some(((sequence, _), ())) =
            pop_ready_front(&mut pending, |(_, ready)| Ok((*ready).then_some(())))?
        {
            emitted.push(sequence);
        }
        assert_eq!(emitted, [1, 2, 3]);
        Ok(())
    }

    #[test]
    fn ready_prefix_waits_for_head_without_blocking_another_pool() -> Result<()> {
        let mut pending = VecDeque::from([(1, false), (2, false), (3, false)]);
        assert!(pop_ready_front(&mut pending, |(_, ready)| Ok((*ready).then_some(())))?.is_none());
        pending[1].1 = true;
        pending[2].1 = true;
        // Later completions cannot pass the still-pending head on a subsequent update.
        assert!(pop_ready_front(&mut pending, |(_, ready)| Ok((*ready).then_some(())))?.is_none());
        let mut independent = VecDeque::from([(4, true)]);
        assert_eq!(
            pop_ready_front(&mut independent, |(_, ready)| Ok((*ready).then_some(())))?,
            Some(((4, true), ()))
        );
        pending.front_mut().unwrap().1 = true;
        let mut emitted = Vec::new();
        while let Some(((sequence, _), ())) =
            pop_ready_front(&mut pending, |(_, ready)| Ok((*ready).then_some(())))?
        {
            emitted.push(sequence);
        }
        assert_eq!(emitted, [1, 2, 3]);
        Ok(())
    }

    #[test]
    #[ignore = "requires an explicitly selected hardware DRM node"]
    fn retirement_error_retains_real_pool_ownership() -> Result<()> {
        let node = std::env::var("GIZMO_DRM_RENDER_NODE")
            .map_err(|_| "set GIZMO_DRM_RENDER_NODE for this hardware check")?;
        let mut producer =
            GpuProducer::new(&node, &GpuFontOptions::default(), ExportOptions::default())?;
        let metrics = producer.renderer().metrics();
        let mut session = Session::replay(crate::SessionOptions {
            cell_width: metrics.width,
            cell_height: metrics.height,
            ..Default::default()
        })?;
        session.feed(b"GPU retirement ownership")?;
        producer.attach(21, true)?;
        producer.update(&mut session, 1)?;
        let fd = producer
            .completion_fds()
            .next()
            .ok_or("missing actual producer fence")?;
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut poll, 1, 5000) } != 1 {
            return Err("producer fence did not become ready for ownership check".into());
        }
        let ready = producer.update(&mut session, 1)?;
        assert!(!ready.is_empty());
        producer.refresh(21)?;
        producer.update(&mut session, 1)?;
        let before = producer.pool_state(21).unwrap();
        assert!(before.pending > 0);
        assert!(before.inflight > 0);
        let error = producer
            .retire_storage(21, |_| Err("controlled close error".into()))
            .unwrap_err();
        assert_eq!(error, "controlled close error");
        let retained = producer.pool_state(21).unwrap();
        assert!(retained.retired);
        assert_eq!(retained.pending, before.pending);
        assert_eq!(retained.inflight, before.inflight);
        assert!(!producer.visible());
        assert!(producer.completion_fds().next().is_none());
        assert!(producer.attach(22, true).is_err());
        assert_eq!(producer.pool_states().count(), 1);
        assert!(
            session
                .read("screen", "plain")?
                .contains("GPU retirement ownership")
        );
        producer.close()?;
        let retained_fd = ready.into_iter().next().unwrap().fd;
        assert!(
            std::fs::File::from(retained_fd)
                .metadata()
                .map_err(|e| e.to_string())?
                .len()
                > 0
        );
        Ok(())
    }

    fn export_hardware_frame(
        producer: &mut GpuProducer,
        session: &mut Session,
        generation: u64,
        revision: u64,
    ) -> Result<()> {
        let mut ready = producer.update(session, revision)?;
        if ready.is_empty() {
            let fd = producer
                .completion_fds()
                .next()
                .ok_or("missing asynchronous export fence")?;
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut poll, 1, 5000) } != 1 || poll.revents & libc::POLLIN == 0 {
                return Err("asynchronous export fence did not become ready".into());
            }
            ready = producer.update(session, revision)?;
        }
        let frame = ready
            .into_iter()
            .next()
            .ok_or("missing completed DMA-BUF export")?;
        assert_eq!(frame.generation, generation);
        let info = session.info();
        assert_eq!(
            (frame.width, frame.height),
            (info.columns * info.cell_width, info.rows * info.cell_height)
        );
        assert!(frame.stride > 0);
        assert!(
            std::fs::File::from(frame.fd.try_clone().map_err(|e| e.to_string())?)
                .metadata()
                .map_err(|e| e.to_string())?
                .len()
                > 0
        );
        producer.release(generation, frame.sequence)?;
        Ok(())
    }

    fn hardware_session(producer: &GpuProducer, text: &[u8]) -> Result<Session> {
        let metrics = producer.renderer().metrics();
        let mut session = Session::replay(crate::SessionOptions {
            columns: 16,
            rows: 3,
            cell_width: metrics.width,
            cell_height: metrics.height,
            ..Default::default()
        })?;
        session.feed(text)?;
        Ok(session)
    }

    #[test]
    #[ignore = "requires an explicitly selected hardware DRM node"]
    fn shared_display_survives_producer_close() -> Result<()> {
        let node = std::env::var("GIZMO_DRM_RENDER_NODE")
            .map_err(|_| "set GIZMO_DRM_RENDER_NODE for this hardware check")?;
        let mut first =
            GpuProducer::new(&node, &GpuFontOptions::default(), ExportOptions::default())?;
        let first_handles = first.device.as_ref().unwrap().handles();
        let mut first_session = hardware_session(&first, b"first producer")?;
        first.attach(1, true)?;
        export_hardware_frame(&mut first, &mut first_session, 1, 1)?;

        // Only display initialization is shared across threads. Each producer
        // and native operation remain on their creating thread. Channels also
        // serialize native bridge calls around the teardown checkpoint.
        std::thread::scope(|scope| -> Result<()> {
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (closed_tx, closed_rx) = std::sync::mpsc::channel();
            let node = &node;
            let survivor = scope.spawn(move || -> Result<()> {
                let mut second =
                    GpuProducer::new(node, &GpuFontOptions::default(), ExportOptions::default())?;
                let second_handles = second.device.as_ref().unwrap().handles();
                let mut second_session = hardware_session(&second, b"second producer")?;
                second.attach(2, true)?;
                export_hardware_frame(&mut second, &mut second_session, 2, 1)?;
                ready_tx
                    .send((
                        second_handles.display as usize,
                        second_handles.context as usize,
                    ))
                    .map_err(|e| e.to_string())?;
                closed_rx.recv().map_err(|e| e.to_string())?;

                second.retire(2)?;
                second.attach(3, true)?;
                second_session.feed(b"\r\nsurvived close")?;
                export_hardware_frame(&mut second, &mut second_session, 3, 2)?;

                let mut third =
                    GpuProducer::new(node, &GpuFontOptions::default(), ExportOptions::default())?;
                let third_handles = third.device.as_ref().unwrap().handles();
                assert_eq!(third_handles.display, second_handles.display);
                assert_ne!(third_handles.context, second_handles.context);
                let mut third_session = hardware_session(&third, b"third producer")?;
                third.attach(4, true)?;
                export_hardware_frame(&mut third, &mut third_session, 4, 1)?;
                second.retire(3)?;
                second.close()?;

                third.retire(4)?;
                third.attach(5, true)?;
                third_session.feed(b"\r\nlast producer")?;
                export_hardware_frame(&mut third, &mut third_session, 5, 2)?;
                third.retire(5)?;
                third.close()?;
                Ok(())
            });
            let (display, context) = ready_rx.recv().map_err(|e| e.to_string())?;
            assert_eq!(display, first_handles.display as usize);
            assert_ne!(context, first_handles.context as usize);
            first.retire(1)?;
            first.close()?;
            closed_tx.send(()).map_err(|e| e.to_string())?;
            survivor
                .join()
                .map_err(|_| "GPU survivor thread panicked")?
        })?;

        // The last lease terminated the display. A new owner must initialize it.
        let mut fresh =
            GpuProducer::new(&node, &GpuFontOptions::default(), ExportOptions::default())?;
        let mut fresh_session = hardware_session(&fresh, b"fresh display")?;
        fresh.attach(6, true)?;
        export_hardware_frame(&mut fresh, &mut fresh_session, 6, 1)?;
        fresh.retire(6)?;
        fresh.close()?;
        Ok(())
    }
}
