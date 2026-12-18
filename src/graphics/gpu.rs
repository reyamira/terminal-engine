//! Owner-thread Ghostty producer. No window, socket, or consumer GPU state.
pub(crate) mod egl;
mod pools;

use crate::{
    EglDevice, GpuDmabufLease, GpuDmabufPool, GpuFontOptions, GpuPendingDmabuf, NativeGpuRenderer,
    Result, Session,
};
use std::{
    collections::{BTreeMap, VecDeque},
    os::unix::fs::{FileTypeExt, MetadataExt},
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
    renderer: NativeGpuRenderer,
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
            return Err(crate::Error::invalid(
                "export concurrency and byte budget must be positive",
            ));
        }
        options.concurrency.checked_add(2).ok_or_else(|| {
            crate::Error::new(
                crate::ErrorKind::LimitExceeded,
                "export slot representation exhausted",
            )
        })?;
        let metadata = std::fs::metadata(node)?;
        if !metadata.file_type().is_char_device() {
            return Err(crate::Error::invalid(
                "render node must be a character device",
            ));
        }
        let device = EglDevice::new(node)?;
        // SAFETY: This object closes pools and renderer before its EGL device.
        let renderer =
            unsafe { NativeGpuRenderer::from_egl(&font.family, font.points, device.handles())? };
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
            return Err(crate::Error::new(
                crate::ErrorKind::Unsupported,
                format!("hardware OpenGL required: {graphics}"),
            ));
        }
        owner.renderer.set_visible(false);
        Ok(owner)
    }
    pub fn renderer(&self) -> &NativeGpuRenderer {
        &self.renderer
    }
    pub fn renderer_mut(&mut self) -> &mut NativeGpuRenderer {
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
    pub fn view_revision(&self) -> u64 {
        self.view_revision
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
        ready_batch(
            &mut self.pools,
            |pools, ready| {
                for (&generation, pool) in pools {
                    if pool.retired {
                        continue;
                    }
                    while let Some((pending, lease)) =
                        pop_ready_front(&mut pool.pending, |pending| {
                            pending.frame.try_complete().map_err(Into::into)
                        })?
                    {
                        ready.push(ReadyFrame {
                            generation,
                            sequence: pending.sequence,
                            revision: pending.revision,
                            fd: lease.fd().try_clone_to_owned()?,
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
                Ok(())
            },
            |pools, ready| {
                // None of this batch reached a consumer. Keep older consumer
                // guards, including those in pools whose retirement failed.
                for frame in ready {
                    pools
                        .get_mut(&frame.generation)
                        .expect("completed frame pool")
                        .leases
                        .remove(&frame.sequence);
                }
                // A failed descriptor clone can discard a completion before it
                // enters `ready`; retry that latest source as well.
                for pool in pools.values_mut().filter(|pool| !pool.retired) {
                    pool.retry = true;
                }
            },
        )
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

/// Consumer guards become externally owned only when the whole batch succeeds.
fn ready_batch<S, T>(
    state: &mut S,
    collect: impl FnOnce(&mut S, &mut Vec<T>) -> Result<()>,
    discard: impl FnOnce(&mut S, Vec<T>),
) -> Result<Vec<T>> {
    let mut ready = Vec::new();
    match collect(state, &mut ready) {
        Ok(()) => Ok(ready),
        Err(error) => {
            discard(state, ready);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests;
