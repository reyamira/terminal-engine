//! Bounded DMA-BUF export storage, readiness polling, leases, and snapshots.

use super::ffi::{
    NativeDmabuf, NativeExportStats, gizmo_dmabuf_poll, gizmo_gpu_dmabuf_pool_copy,
    gizmo_gpu_dmabuf_pool_free, gizmo_gpu_dmabuf_pool_new, gizmo_gpu_dmabuf_pool_stats,
    native_error,
};
use super::{GpuError, GpuErrorKind, GpuFrame, GpuRenderer, Result};
use std::{
    ffi::{CString, c_void},
    marker::PhantomData,
    ptr::NonNull,
    rc::Rc,
};

/// Independent immutable, producer-completed linear ARGB8888 snapshot.
/// Its owned FD preserves the contents after all renderer and pool teardown.
/// Rows start at the top. Bytes are premultiplied BGRA in sRGB encoding.
#[derive(Debug)]
pub struct GpuDmabuf {
    /// Owned immutable storage descriptor.
    pub fd: std::os::fd::OwnedFd,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Byte distance between adjacent rows.
    pub stride: u32,
    /// Byte offset of the first top-left pixel.
    pub offset: u32,
    /// DRM format code, always ARGB8888.
    pub fourcc: u32,
    /// DRM layout modifier, always linear (zero).
    pub modifier: u64,
}
#[derive(Debug, Default)]
struct ExportSlot {
    leases: std::sync::atomic::AtomicUsize,
}
/// A reusable export slot retained until its last lease drops.
///
/// This is not an independent immutable snapshot. A descriptor clone does not
/// prevent reuse. Keep the lease until every consumer read completes, or until
/// an unconsumed frame is safely discarded. No consumer may write this storage.
#[derive(Debug)]
pub struct GpuDmabufLease {
    fd: std::os::fd::OwnedFd,
    slot: std::sync::Arc<ExportSlot>,
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
    /// Byte distance between rows, including padding.
    pub stride: u32,
    /// Byte offset of the first top-left pixel.
    pub offset: u32,
    /// DRM format, always ARGB8888.
    pub fourcc: u32,
    /// DRM modifier, always linear.
    pub modifier: u64,
}
impl GpuDmabufLease {
    /// Borrow the descriptor while retaining the storage reuse guard.
    pub fn fd(&self) -> std::os::fd::BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.fd.as_fd()
    }
    /// Retain the same read-only frame and its storage reuse guard.
    pub fn try_clone(&self) -> Result<Self> {
        let fd = self.fd.try_clone()?;
        self.slot
            .leases
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            fd,
            slot: self.slot.clone(),
            width: self.width,
            height: self.height,
            stride: self.stride,
            offset: self.offset,
            fourcc: self.fourcc,
            modifier: self.modifier,
        })
    }
}
impl Drop for GpuDmabufLease {
    fn drop(&mut self) {
        self.slot
            .leases
            .fetch_sub(1, std::sync::atomic::Ordering::Release);
    }
}
#[derive(Debug, Default)]
struct ReadinessStats {
    polls: std::sync::atomic::AtomicU64,
    pending: std::sync::atomic::AtomicU64,
}
/// A submitted export that cannot reach a consumer before its native fence signals.
/// Dropping it never waits. The pool still checks the fence before reusing storage.
#[derive(Debug)]
pub struct GpuPendingDmabuf {
    frame: Option<GpuDmabufLease>,
    fence: std::os::fd::OwnedFd,
    stats: std::sync::Arc<ReadinessStats>,
}
impl GpuPendingDmabuf {
    /// Borrow the native sync_file for event-driven completion notification.
    /// Readability means call `try_complete`; it does not transfer the frame.
    /// A duplicate FD remains valid independently of the renderer and pool.
    pub fn completion_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.fence.as_fd()
    }
    /// Poll the native sync_file with a zero timeout, independently of EGL lifetime.
    /// `None` means schedule another wake; it never means the frame was discarded.
    /// After completion, another call returns an error.
    pub fn try_complete(&mut self) -> Result<Option<GpuDmabufLease>> {
        use std::{os::fd::AsRawFd, sync::atomic::Ordering::Relaxed};
        if self.frame.is_none() {
            return Err("DMA-BUF completion was already taken".into());
        }
        self.stats.polls.fetch_add(1, Relaxed);
        // SAFETY: The owned sync_file remains live, and native uses poll with timeout zero.
        match unsafe { gizmo_dmabuf_poll(self.fence.as_raw_fd()) } {
            0 => {
                self.stats.pending.fetch_add(1, Relaxed);
                Ok(None)
            }
            1 => Ok(self.frame.take()),
            status => Err(GpuError::with_source(
                GpuErrorKind::RecoveryRequired,
                std::io::Error::from_raw_os_error(-status),
            )),
        }
    }
}
/// An independent snapshot waiting for producer completion.
/// Polling and dropping do not use GL, wait, or require a live renderer.
#[derive(Debug)]
pub struct GpuPendingSnapshot {
    pending: GpuPendingDmabuf,
}
impl GpuPendingSnapshot {
    /// Poll with a zero timeout. The returned snapshot has no pool reuse rule.
    pub fn try_complete(&mut self) -> Result<Option<GpuDmabuf>> {
        self.pending
            .try_complete()?
            .map(|frame| {
                // The one-shot pool has closed, so no producer can ever overwrite this FD.
                Ok(GpuDmabuf {
                    fd: frame.fd.try_clone()?,
                    width: frame.width,
                    height: frame.height,
                    stride: frame.stride,
                    offset: frame.offset,
                    fourcc: frame.fourcc,
                    modifier: frame.modifier,
                })
            })
            .transpose()
    }
}
/// Measured export work. A submission is one GPU blit, not a CPU pixel transfer.
#[derive(Clone, Copy, Debug, Default)]
pub struct GpuDmabufStats {
    /// Successfully allocated GBM, EGLImage, texture, and framebuffer slot sets.
    pub allocations: u64,
    /// Submissions that reused an existing slot set at the same size.
    pub reuses: u64,
    /// Submitted GPU export blits.
    pub submissions: u64,
    /// Requests rejected because every suitable slot was retained or pending.
    pub backpressure: u64,
    /// Bytes of the pool's GBM storage, using stride times height, excluding driver and importer caches.
    pub allocated_bytes: u64,
    /// Highest allocated storage total.
    pub peak_bytes: u64,
    /// Bytes retained by pending or ready frame leases, including old sizes.
    pub outstanding_bytes: u64,
    /// Zero-timeout readiness calls made by pending frames.
    pub readiness_polls: u64,
    /// Readiness calls that found producer work still pending.
    pub pending_polls: u64,
    /// Zero-timeout fence polls protecting reuse of dropped or idle producer slots.
    pub reuse_polls: u64,
}
/// Fixed-slot Linux GPU export storage with an optional byte budget.
///
/// A full pool returns `None`; callers must retain a latest-revision retry flag.
/// Do not queue terminal revisions. Retry the latest texture when a slot returns,
/// even when the renderer has no new dirty rows. Frame and callback destruction
/// never execute GL or wait. Pool cleanup runs only on its owner thread.
/// The external EGL host lifetime contract also covers this pool until closure.
#[derive(Debug)]
pub struct GpuDmabufPool {
    native: Option<NonNull<c_void>>,
    slots: Vec<(std::sync::Arc<ExportSlot>, u64)>,
    idle: Vec<u8>,
    readiness: std::sync::Arc<ReadinessStats>,
    native_stats: NativeExportStats,
    backpressure: u64,
    thread_bound: PhantomData<Rc<()>>,
}
impl GpuDmabufPool {
    /// Create a positive number of slots with an explicit total storage byte limit.
    /// `u64::MAX` disables the configured byte cap; slot leases still bound in-flight frames.
    /// The DRM node must match the renderer. Native fence export is required.
    pub fn new(
        renderer: &GpuRenderer,
        render_node: &str,
        slots: u32,
        byte_budget: u64,
    ) -> Result<Self> {
        if slots == 0 || byte_budget == 0 {
            return Err(GpuError::new(
                GpuErrorKind::InvalidInput,
                "export pool requires positive slots and a positive byte budget",
            ));
        }
        let count = usize::try_from(slots)
            .map_err(|error| GpuError::with_source(GpuErrorKind::LimitExceeded, error))?;
        let mut storage = Vec::new();
        storage.try_reserve_exact(count)?;
        let mut idle = Vec::new();
        idle.try_reserve_exact(count)?;
        storage.extend((0..count).map(|_| (std::sync::Arc::new(ExportSlot::default()), 0)));
        idle.resize(count, 0);
        let node = CString::new(render_node)
            .map_err(|error| GpuError::with_source(GpuErrorKind::InvalidInput, error))?;
        let mut native = std::ptr::null_mut();
        // SAFETY: Native retains the existing device group and creates its own shared context.
        if unsafe {
            gizmo_gpu_dmabuf_pool_new(
                renderer.raw()?,
                node.as_ptr(),
                slots,
                byte_budget,
                &mut native,
            )
        } != 0
        {
            return Err(native_error("cannot create asynchronous DMA-BUF pool"));
        }
        Ok(Self {
            native: NonNull::new(native),
            slots: storage,
            idle,
            readiness: Default::default(),
            native_stats: Default::default(),
            backpressure: 0,
            thread_bound: PhantomData,
        })
    }
    /// Read counters without GPU synchronization or pixel access.
    pub fn stats(&self) -> GpuDmabufStats {
        use std::sync::atomic::Ordering::Relaxed;
        let mut native = self.native_stats;
        if let Some(pool) = self.native {
            // SAFETY: Native statistics contain only owner-thread CPU counters.
            unsafe { gizmo_gpu_dmabuf_pool_stats(pool.as_ptr(), &mut native) };
        }
        let outstanding: u64 = self
            .slots
            .iter()
            .filter(|(slot, _)| slot.leases.load(std::sync::atomic::Ordering::Acquire) > 0)
            .map(|(_, bytes)| *bytes)
            .sum();
        GpuDmabufStats {
            allocations: native.allocations,
            reuses: native.reuses,
            submissions: native.submissions,
            backpressure: self.backpressure,
            allocated_bytes: if self.native.is_some() {
                native.allocated_bytes.max(outstanding)
            } else {
                outstanding
            },
            peak_bytes: native.peak_bytes,
            outstanding_bytes: outstanding,
            reuse_polls: native.reuse_polls,
            readiness_polls: self.readiness.polls.load(Relaxed),
            pending_polls: self.readiness.pending.load(Relaxed),
        }
    }
    /// Delete pool GL objects on their owner context without waiting for GPU work.
    /// Pending fences and outstanding immutable leases remain valid independently.
    pub fn close(&mut self) -> Result<()> {
        if let Some(pool) = self.native {
            // SAFETY: Pool GL cleanup uses its own retained context. GL deletion is deferred by the driver.
            unsafe { gizmo_gpu_dmabuf_pool_stats(pool.as_ptr(), &mut self.native_stats) };
            if unsafe { gizmo_gpu_dmabuf_pool_free(pool.as_ptr()) } != 0 {
                return Err(native_error(
                    "cannot close DMA-BUF pool; native resources remain owned",
                ));
            }
            self.native = None;
        }
        Ok(())
    }
}
impl Drop for GpuDmabufPool {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("{error}");
        }
    }
}

impl GpuFrame<'_> {
    /// Submit a GPU-only export without waiting for producer completion.
    /// `None` reports bounded backpressure. The caller must retry the latest
    /// texture after a slot returns, even when rendering reports no changes.
    /// Poll a returned frame before passing it to a consumer.
    pub fn export_pooled_dmabuf(
        &mut self,
        pool: &mut GpuDmabufPool,
    ) -> Result<Option<GpuPendingDmabuf>> {
        if self.consumed {
            return Err("frame already has a consumer".into());
        }
        let native = pool.native.ok_or("DMA-BUF pool is closed")?;
        for ((slot, _), idle) in pool.slots.iter().zip(&mut pool.idle) {
            *idle = u8::from(slot.leases.load(std::sync::atomic::Ordering::Acquire) == 0);
        }
        for index in 0..pool.slots.len() {
            if pool.idle[index] == 0 {
                continue;
            }
            let mut out = NativeDmabuf {
                fd: -1,
                width: 0,
                height: 0,
                stride: 0,
                offset: 0,
                fourcc: 0,
                modifier: 0,
                fence: -1,
            };
            // SAFETY: The exclusive frame lease protects the source. Native checks the group,
            // retains dropped producers until ready, and returns a distinct source completion fence.
            let status = unsafe {
                gizmo_gpu_dmabuf_pool_copy(
                    native.as_ptr(),
                    self.renderer.raw()?,
                    index as u32,
                    pool.idle.as_ptr(),
                    &mut out,
                    &mut self.completion,
                )
            };
            self.consumed = !self.completion.is_null();
            if status == 3 {
                continue;
            }
            if status != 0 {
                return Err(native_error("cannot submit linear DMA-BUF export"));
            }
            use std::os::fd::FromRawFd;
            let slot = pool.slots[index].0.clone();
            slot.leases.store(1, std::sync::atomic::Ordering::Relaxed);
            pool.slots[index].1 = u64::from(out.stride) * u64::from(out.height);
            // SAFETY: Native transferred two unique descriptors on success.
            let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(out.fd) };
            let fence = unsafe { std::os::fd::OwnedFd::from_raw_fd(out.fence) };
            return Ok(Some(GpuPendingDmabuf {
                frame: Some(GpuDmabufLease {
                    fd,
                    slot,
                    width: out.width,
                    height: out.height,
                    stride: out.stride,
                    offset: out.offset,
                    fourcc: out.fourcc,
                    modifier: out.modifier,
                }),
                fence,
                stats: pool.readiness.clone(),
            }));
        }
        pool.backpressure += 1;
        Ok(None)
    }
    /// Submit an independent immutable snapshot, with intentionally one-shot storage.
    /// Unlike pooled leases, its FD alone keeps the contents immutable indefinitely.
    /// Native fence export is required. Poll the result before consuming the snapshot.
    pub fn export_dmabuf(&mut self, render_node: &str) -> Result<GpuPendingSnapshot> {
        if self.consumed {
            return Err("frame already has a consumer".into());
        }
        let mut pool = GpuDmabufPool::new(self.renderer, render_node, 1, u64::MAX)?;
        let pending = self
            .export_pooled_dmabuf(&mut pool)?
            .ok_or("new snapshot pool unexpectedly full")?;
        pool.close()?;
        Ok(GpuPendingSnapshot { pending })
    }
}
