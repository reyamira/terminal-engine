//! Pooled Vulkan export with explicit sync_file transport in both directions.
//!
//! Call `reclaim` after a completion FD becomes readable, or before publishing
//! new work. Unfinished leases quarantine their slot. Drops defer native cleanup
//! to WGPU queue completion without waiting. Keep application-owned queues alive
//! until servicing completion or calling [`shutdown`].
use crate::{Error, ErrorKind, Result, sync_file::SyncFile, vulkan};
use ash::vk;
use std::{
    os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use wgpu::hal::api::Vulkan;

/// Single-plane DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR storage metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameInfo {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub revision: u64,
    pub slot: usize,
}

/// Transferable descriptors. The storage lease must remain alive until release.
/// Transport both FDs with SCM_RIGHTS; dropping descriptors does not release storage.
#[derive(Debug)]
pub struct FrameDescriptor {
    pub info: FrameInfo,
    pub dmabuf: OwnedFd,
    pub acquire: SyncFile,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PoolStats {
    pub slots: usize,
    pub available: usize,
    pub leased: usize,
    pub pending: usize,
    pub quarantined: usize,
    pub published: u64,
    pub completed: u64,
    pub reuses: u64,
}

struct Allocation {
    raw: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    fd: Option<OwnedFd>,
    signal: vk::Semaphore,
    wait: vk::Semaphore,
    info: FrameInfo,
    initialized: bool,
    uncertain: bool,
    completed: Arc<AtomicBool>,
}

impl Allocation {
    fn new(device: &wgpu::Device, width: u32, height: u32, slot: usize) -> Result<Self> {
        let hal = unsafe { device.as_hal::<Vulkan>() }
            .ok_or_else(|| Error::unsupported("missing Vulkan producer"))?;
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        for extension in [
            ash::khr::external_memory_fd::NAME,
            ash::ext::external_memory_dma_buf::NAME,
            ash::ext::image_drm_format_modifier::NAME,
            ash::khr::external_semaphore_fd::NAME,
        ] {
            if !hal.enabled_device_extensions().contains(&extension) {
                return Err(Error::unsupported(format!(
                    "WGPU device did not enable {extension:?}"
                )));
            }
        }
        let usage = vk::ImageUsageFlags::TRANSFER_DST
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::SAMPLED;
        let handle = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
        let mut modifier = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
            .drm_format_modifier(0)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(handle);
        let info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(vk::Format::B8G8R8A8_UNORM)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .push_next(&mut modifier)
            .push_next(&mut external);
        let mut external_properties = vk::ExternalImageFormatProperties::default();
        let mut properties =
            vk::ImageFormatProperties2::default().push_next(&mut external_properties);
        unsafe {
            instance.get_physical_device_image_format_properties2(physical, &info, &mut properties)
        }?;
        let max_extent = properties.image_format_properties.max_extent;
        if !external_properties
            .external_memory_properties
            .external_memory_features
            .contains(
                vk::ExternalMemoryFeatureFlags::EXPORTABLE
                    | vk::ExternalMemoryFeatureFlags::IMPORTABLE,
            )
            || width > max_extent.width
            || height > max_extent.height
        {
            return Err(Error::unsupported(
                "linear BGRA8 DMA-BUF export/import is unsupported at this extent",
            ));
        }
        let modifiers = [0u64];
        let mut modifier_list =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
        let mut external_create = vk::ExternalMemoryImageCreateInfo::default().handle_types(handle);
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::B8G8R8A8_UNORM)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut modifier_list)
            .push_next(&mut external_create);
        let raw = hal.raw_device().clone();
        let image = unsafe { raw.create_image(&image_info, None) }?;
        let mut allocation = Self {
            raw,
            image,
            memory: vk::DeviceMemory::null(),
            fd: None,
            signal: vk::Semaphore::null(),
            wait: vk::Semaphore::null(),
            initialized: false,
            uncertain: false,
            completed: Arc::new(AtomicBool::new(true)),
            info: FrameInfo {
                width,
                height,
                stride: 0,
                offset: 0,
                fourcc: u32::from_le_bytes(*b"AR24"),
                modifier: 0,
                revision: 0,
                slot,
            },
        };
        let requirements = unsafe { allocation.raw.get_image_memory_requirements(image) };
        let memory_properties = unsafe { instance.get_physical_device_memory_properties(physical) };
        let memory_type = (0..memory_properties.memory_type_count)
            .find(|index| {
                requirements.memory_type_bits & (1 << index) != 0
                    && memory_properties.memory_types[*index as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            })
            .ok_or_else(|| Error::unsupported("no device-local export memory type"))?;
        let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(handle);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let memory_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type)
            .push_next(&mut export)
            .push_next(&mut dedicated);
        allocation.memory = unsafe { allocation.raw.allocate_memory(&memory_info, None) }?;
        unsafe {
            allocation
                .raw
                .bind_image_memory(image, allocation.memory, 0)
        }?;
        let layout = unsafe {
            allocation.raw.get_image_subresource_layout(
                image,
                vk::ImageSubresource::default()
                    .aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
            )
        };
        allocation.info.stride = layout.row_pitch.try_into()?;
        allocation.info.offset = layout.offset.try_into()?;
        let fd_api = ash::khr::external_memory_fd::Device::new(instance, &allocation.raw);
        let fd = unsafe {
            fd_api.get_memory_fd(
                &vk::MemoryGetFdInfoKHR::default()
                    .memory(allocation.memory)
                    .handle_type(handle),
            )
        }?;
        allocation.fd = Some(unsafe { OwnedFd::from_raw_fd(fd) });
        allocation.signal = semaphore(&allocation.raw, true)?;
        allocation.wait = semaphore(&allocation.raw, false)?;
        Ok(allocation)
    }
}

fn semaphore(raw: &ash::Device, exportable: bool) -> Result<vk::Semaphore> {
    let mut export = vk::ExportSemaphoreCreateInfo::default()
        .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
    let mut info = vk::SemaphoreCreateInfo::default();
    if exportable {
        info = info.push_next(&mut export);
    }
    Ok(unsafe { raw.create_semaphore(&info, None) }?)
}

// Queue callbacks retain submitted allocations until local GPU completion.
impl Drop for Allocation {
    fn drop(&mut self) {
        unsafe {
            self.raw.destroy_semaphore(self.signal, None);
            self.raw.destroy_semaphore(self.wait, None);
            self.raw.destroy_image(self.image, None);
            if self.memory != vk::DeviceMemory::null() {
                self.raw.free_memory(self.memory, None);
            }
        }
    }
}

struct NativeSemaphores {
    raw: ash::Device,
    wait: vk::Semaphore,
    signal: vk::Semaphore,
}
impl Drop for NativeSemaphores {
    fn drop(&mut self) {
        unsafe {
            self.raw.destroy_semaphore(self.wait, None);
            self.raw.destroy_semaphore(self.signal, None);
        }
    }
}

struct ConsumerResources {
    device: wgpu::Device,
    texture: wgpu::Texture,
    wait: vk::Semaphore,
    signal: vk::Semaphore,
    native: Option<NativeSemaphores>,
    uncertain: bool,
    completed: Arc<AtomicBool>,
}

// A callback must never retain a WGPU device, queue, or texture: these can lead
// back to the queue that owns it. ash::Device is only a non-owning dispatch table.
// WGPU 31 keeps its Device alive while firing these callbacks, including on
// Queue::drop. Failed polling does not synthesize successful completion.
fn retire_consumer(queue: &wgpu::Queue, resources: &mut ConsumerResources) {
    if let Some(native) = resources.native.take() {
        if resources.uncertain {
            // An unwinding submit has no trustworthy completion index. Leave
            // raw handles allocated rather than retaining a WGPU owner or using
            // a callback for earlier work as proof. Recovery needs device teardown.
            std::mem::forget(native);
        } else {
            let completed = resources.completed.clone();
            queue.on_submitted_work_done(move || {
                drop(native);
                completed.store(true, Ordering::Release);
            });
        }
    }
}

/// Waits for this device's submitted work and retirement callbacks once.
///
/// Drop frames and pools first, but retain the application-owned queue. This is
/// the only interop operation that waits. Timeout/poll failure does not authorize
/// native destruction; service the queue again or abandon the device.
///
/// WGPU's own final queue destructor can wait without a timeout. This function
/// does not replace or bound that upstream destructor.
pub fn shutdown(device: &wgpu::Device, timeout: std::time::Duration) -> Result<()> {
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(timeout),
        })
        .map(|_| ())
        .map_err(|error| {
            let kind = if matches!(error, wgpu::PollError::Timeout) {
                ErrorKind::Timeout
            } else {
                ErrorKind::RecoveryRequired
            };
            Error::new(kind, format!("interop shutdown: {error}"))
        })
}

// Finish encoding before staging. Always remove leftovers, including on unwind:
// WGPU can reject a submit before the HAL consumes its semaphore lists.
struct StagedSemaphores<'a> {
    queue: &'a wgpu::Queue,
    wait: vk::Semaphore,
    signal: vk::Semaphore,
}
impl Drop for StagedSemaphores<'_> {
    fn drop(&mut self) {
        if let Some(hal) = unsafe { self.queue.as_hal::<Vulkan>() } {
            hal.remove_wait_semaphore(self.wait);
            hal.remove_signal_semaphore(self.signal);
        }
    }
}

enum State {
    Available(Option<SyncFile>),
    Leased,
    Pending { fence: SyncFile },
    Quarantined,
}
struct Slot {
    allocation: Option<Allocation>,
    state: State,
    source: Option<wgpu::Texture>,
    uses: u64,
}
struct Inner {
    device: wgpu::Device,
    queue: wgpu::Queue,
    width: u32,
    height: u32,
    slots: Vec<Slot>,
    published: u64,
    completed: u64,
}
impl Drop for Inner {
    fn drop(&mut self) {
        let mut slots = std::mem::take(&mut self.slots);
        for slot in &mut slots {
            // Tracked producer transitions retain source images independently.
            slot.source = None;
            if slot.allocation.as_ref().is_some_and(|a| a.uncertain) {
                // An unwinding submit has no trustworthy completion index.
                std::mem::forget(slot.allocation.take());
            }
        }
        if slots.iter().all(|slot| {
            slot.allocation
                .as_ref()
                .is_none_or(|allocation| allocation.completed.load(Ordering::Acquire))
        }) {
            return;
        }
        // No WGPU handle remains in slots. The queue owns the callback and keeps
        // its raw device alive until after callback invocation.
        self.queue.on_submitted_work_done(move || drop(slots));
    }
}

// Move a reserved allocation out of the mutex before calling WGPU. Submissions can
// drive callbacks that drop other leases. Errors return the allocation quarantined.
struct Publication {
    inner: Arc<Mutex<Inner>>,
    index: usize,
    allocation: Option<Allocation>,
}
impl Drop for Publication {
    fn drop(&mut self) {
        if let Some(allocation) = self.allocation.take() {
            let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            inner.slots[self.index].allocation = Some(allocation);
        }
    }
}

/// Fixed-size, bounded native storage. Owned leases retain the pool through `Arc`.
///
/// This is a Vulkan-only API, not portable WGPU texture export. It supports linear
/// AR24 on the same physical device, with dedicated memory and explicit ownership.
/// The caller serializes host queue submissions during each method (see `new`).
pub struct ExportPool {
    inner: Arc<Mutex<Inner>>,
}

impl ExportPool {
    /// # Safety
    /// `queue` must belong to `device`. Serialize all queue submissions during
    /// publish/acquire/release, including submissions from user callbacks: HAL
    /// semaphore staging applies to the next WGPU submission. Do not destroy
    /// either WGPU device while this pool or its leases exist.
    pub unsafe fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        slots: usize,
    ) -> Result<Self> {
        if width == 0 || height == 0 || slots == 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "export extent and slot count must be positive",
            ));
        }
        let mut allocations = Vec::with_capacity(slots);
        for index in 0..slots {
            allocations.push(Slot {
                allocation: Some(Allocation::new(device, width, height, index)?),
                state: State::Available(None),
                source: None,
                uses: 0,
            });
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(Inner {
                device: device.clone(),
                queue: queue.clone(),
                width,
                height,
                slots: allocations,
                published: 0,
                completed: 0,
            })),
        })
    }

    /// Reclaims only successfully signalled consumer fences. Never waits.
    pub fn reclaim(&mut self) -> Result<usize> {
        let mut inner = self.inner.lock().map_err(|_| "export pool lock poisoned")?;
        reclaim(&mut inner)
    }
    /// Duplicates pending release FDs for registration with the caller's event loop.
    pub fn completion_fds(&self) -> Result<Vec<OwnedFd>> {
        let inner = self.inner.lock().map_err(|_| "export pool lock poisoned")?;
        inner
            .slots
            .iter()
            .filter_map(|slot| match &slot.state {
                State::Pending { fence, .. } => fence.fd(),
                _ => None,
            })
            .map(|fd| Ok(fd.try_clone_to_owned()?))
            .collect()
    }
    pub fn stats(&self) -> Result<PoolStats> {
        let inner = self.inner.lock().map_err(|_| "export pool lock poisoned")?;
        let mut stats = PoolStats {
            slots: inner.slots.len(),
            published: inner.published,
            completed: inner.completed,
            reuses: inner
                .slots
                .iter()
                .map(|slot| slot.uses.saturating_sub(1))
                .sum(),
            ..Default::default()
        };
        for slot in &inner.slots {
            match slot.state {
                State::Available(_) => stats.available += 1,
                State::Leased => stats.leased += 1,
                State::Pending { .. } => stats.pending += 1,
                State::Quarantined => stats.quarantined += 1,
            }
        }
        Ok(stats)
    }

    /// Copies a BGRA8 COPY_SRC texture to a free slot. `None` means backpressure.
    /// The returned acquire fence can be unsignalled; consumers must wait on the GPU.
    ///
    /// # Safety
    /// `source` must belong to the producer device and remain intact until its
    /// lease completes. The queue serialization contract from `new` applies.
    pub unsafe fn try_publish(
        &mut self,
        source: &wgpu::Texture,
        revision: u64,
    ) -> Result<Option<ExportLease>> {
        let (mut publication, release, device, queue, width, height) = {
            let mut inner = self.inner.lock().map_err(|_| "export pool lock poisoned")?;
            if source.format() != wgpu::TextureFormat::Bgra8Unorm
                || source.width() != inner.width
                || source.height() != inner.height
                || source.depth_or_array_layers() != 1
                || source.sample_count() != 1
                || source.dimension() != wgpu::TextureDimension::D2
                || !source.usage().contains(wgpu::TextureUsages::COPY_SRC)
            {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "export source must be single-sample BGRA8 COPY_SRC with the pool extent",
                ));
            }
            reclaim(&mut inner)?;
            let Some(index) = inner
                .slots
                .iter()
                .position(|slot| matches!(slot.state, State::Available(_)))
            else {
                return Ok(None);
            };
            let slot = &mut inner.slots[index];
            let State::Available(release) = std::mem::replace(&mut slot.state, State::Quarantined)
            else {
                unreachable!()
            };
            slot.source = Some(source.clone());
            let allocation = slot.allocation.take();
            (
                Publication {
                    inner: self.inner.clone(),
                    index,
                    allocation,
                },
                release,
                inner.device.clone(),
                inner.queue.clone(),
                inner.width,
                inner.height,
            )
        };
        let allocation = publication
            .allocation
            .as_mut()
            .expect("reserved allocation");
        let hal = unsafe { device.as_hal::<Vulkan>() }
            .ok_or_else(|| Error::unsupported("missing Vulkan producer"))?;
        let source_image = {
            let source_hal = unsafe { source.as_hal::<Vulkan>() }
                .ok_or_else(|| Error::unsupported("missing Vulkan source"))?;
            unsafe { source_hal.raw_handle() }
        };
        let api = ash::khr::external_semaphore_fd::Device::new(
            hal.shared_instance().raw_instance(),
            &allocation.raw,
        );
        let family = hal.queue_family_index();
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        let acquire = vk::ImageMemoryBarrier::default()
            .image(allocation.image)
            .subresource_range(range)
            .old_layout(if allocation.initialized {
                vk::ImageLayout::GENERAL
            } else {
                vk::ImageLayout::UNDEFINED
            })
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .src_queue_family_index(if allocation.initialized {
                vk::QUEUE_FAMILY_EXTERNAL
            } else {
                vk::QUEUE_FAMILY_IGNORED
            })
            .dst_queue_family_index(if allocation.initialized {
                family
            } else {
                vk::QUEUE_FAMILY_IGNORED
            })
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
        let release_barrier = vk::ImageMemoryBarrier::default()
            .image(allocation.image)
            .subresource_range(range)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(family)
            .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE);
        let mut transition = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("prepare export COPY_SRC"),
        });
        transition.transition_resources(
            std::iter::empty(),
            std::iter::once(wgpu::TextureTransition {
                texture: source,
                selector: None,
                state: wgpu::TextureUses::COPY_SRC,
            }),
        );
        // WGPU forbids tracked and raw work in one encoder. One submission orders both.
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("copy and release DMA-BUF"),
        });
        let mut encoded = false;
        unsafe {
            encoder.as_hal_mut::<Vulkan, _, _>(|encoder| {
                if let Some(encoder) = encoder {
                    let command = encoder.raw_handle();
                    allocation.raw.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[acquire],
                    );
                    let layers = vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1);
                    let region = vk::ImageCopy::default()
                        .src_subresource(layers)
                        .dst_subresource(layers)
                        .extent(vk::Extent3D {
                            width,
                            height,
                            depth: 1,
                        });
                    allocation.raw.cmd_copy_image(
                        command,
                        source_image,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        allocation.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[region],
                    );
                    allocation.raw.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[release_barrier],
                    );
                    encoded = true;
                }
            });
        }
        if !encoded {
            return Err(Error::unsupported("cannot encode native export"));
        }
        drop(hal);
        let dmabuf = allocation
            .fd
            .as_ref()
            .ok_or("missing DMA-BUF")?
            .try_clone()?;
        let commands = [transition.finish(), encoder.finish()];
        if let Some(release) = release {
            // Storage readiness can precede local submission retirement. Vulkan
            // forbids importing into a semaphore still associated with that
            // submission, even when the next queue use would be ordered.
            if !allocation.completed.load(Ordering::Acquire) {
                let wait = semaphore(&allocation.raw, false)?;
                let previous = std::mem::replace(&mut allocation.wait, wait);
                let native = NativeSemaphores {
                    raw: allocation.raw.clone(),
                    wait: previous,
                    signal: vk::Semaphore::null(),
                };
                queue.on_submitted_work_done(move || drop(native));
            }
            unsafe { release.import(&api, allocation.wait) }?;
        }
        let staged = StagedSemaphores {
            queue: &queue,
            wait: allocation.wait,
            signal: allocation.signal,
        };
        {
            let queue_hal = unsafe { queue.as_hal::<Vulkan>() }
                .ok_or_else(|| Error::unsupported("missing Vulkan queue"))?;
            if allocation.initialized {
                queue_hal.add_wait_semaphore(
                    allocation.wait,
                    None,
                    vk::PipelineStageFlags::TRANSFER,
                );
            }
            queue_hal.add_signal_semaphore(allocation.signal, None);
        }
        allocation.completed = Arc::new(AtomicBool::new(false));
        allocation.uncertain = true;
        let submitted = queue.submit(commands);
        drop(staged);
        // On native WGPU 31, None means the submission did not start.
        allocation.uncertain = false;
        if submitted.is_none() {
            return Err(Error::new(
                ErrorKind::RecoveryRequired,
                "producer submission did not start; discard this pool",
            ));
        }
        allocation.initialized = true;
        let completed = allocation.completed.clone();
        queue.on_submitted_work_done(move || completed.store(true, Ordering::Release));
        let ready = unsafe { SyncFile::export(&api, allocation.signal) }?;
        allocation.info.revision = revision;
        let info = allocation.info;
        let index = publication.index;
        {
            let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            let slot = &mut inner.slots[index];
            slot.allocation = publication.allocation.take();
            slot.uses += 1;
            slot.state = State::Leased;
            inner.published += 1;
        }
        Ok(Some(ExportLease {
            inner: self.inner.clone(),
            index,
            descriptor: Some(FrameDescriptor {
                info,
                dmabuf,
                acquire: ready,
            }),
            released: false,
        }))
    }
}

fn reclaim(inner: &mut Inner) -> Result<usize> {
    // Fence readiness permits storage reuse, independently of local semaphore
    // retirement. Queue callbacks own those raw objects without retaining a pool.
    let mut count = 0;
    for slot in &mut inner.slots {
        let signalled = match &slot.state {
            State::Pending { fence, .. } => fence.is_signalled(),
            _ => continue,
        };
        match signalled {
            Ok(false) => continue,
            Err(error) => {
                slot.state = State::Quarantined;
                return Err(error);
            }
            Ok(true) => {}
        }
        if let State::Pending { fence } = std::mem::replace(&mut slot.state, State::Quarantined) {
            slot.source = None;
            slot.state = State::Available(Some(fence));
            inner.completed += 1;
            count += 1;
        }
    }
    Ok(count)
}

/// Exclusive storage lease. Dropping without release quarantines the slot.
/// The pool and producer source remain alive until release completion or shutdown.
pub struct ExportLease {
    inner: Arc<Mutex<Inner>>,
    index: usize,
    descriptor: Option<FrameDescriptor>,
    released: bool,
}
impl ExportLease {
    pub fn info(&self) -> FrameInfo {
        self.descriptor.as_ref().expect("active lease").info
    }
    pub fn dmabuf_fd(&self) -> BorrowedFd<'_> {
        self.descriptor
            .as_ref()
            .expect("active lease")
            .dmabuf
            .as_fd()
    }
    pub fn acquire_fence(&self) -> &SyncFile {
        &self.descriptor.as_ref().expect("active lease").acquire
    }
    /// Returns independent owned descriptors suitable for transport to another process.
    pub fn descriptor(&self) -> Result<FrameDescriptor> {
        let descriptor = self.descriptor.as_ref().ok_or("lease already imported")?;
        Ok(FrameDescriptor {
            info: descriptor.info,
            dmabuf: descriptor.dmabuf.try_clone()?,
            acquire: descriptor.acquire.try_clone()?,
        })
    }
    /// Returns after submitting the acquire. No CPU producer wait is performed.
    ///
    /// # Safety
    /// `queue` must belong to `device`; the host must serialize queue submissions
    /// during this method and `ImportedLease::release`. Both devices must refer to
    /// the same physical device. No external consumer may use this lease as well.
    /// Keep the imported texture intact through release. Never use a cloned
    /// imported texture after release or submit consumer work from a callback
    /// during acquire/release.
    pub unsafe fn acquire(
        mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<ImportedLease> {
        let descriptor = self.descriptor.take().ok_or("lease already imported")?;
        let producer_device = self
            .inner
            .lock()
            .map_err(|_| "export pool lock poisoned")?
            .device
            .clone();
        if vulkan::device_uuid(&producer_device)? != vulkan::device_uuid(device)? {
            return Err(Error::unsupported(
                "cross-physical-device import is unsupported",
            ));
        }
        let imported = unsafe { ConsumerFrame::acquire(descriptor, device, queue) }?;
        Ok(ImportedLease {
            lease: Some(self),
            imported: Some(imported),
        })
    }
    /// Records the external consumer's completion fence without waiting.
    ///
    /// # Safety
    /// All consumers must have submitted their final use and released the image to
    /// QUEUE_FAMILY_EXTERNAL in GENERAL layout before signalling this fence. No
    /// consumer may access storage after the fence signals. The acquire fence must
    /// have gated all consumer work. This includes duplicated/transferred descriptors.
    pub unsafe fn release_after(mut self, fence: SyncFile) -> Result<()> {
        self.finish(fence)
    }
    fn finish(&mut self, fence: SyncFile) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let slot = &mut inner.slots[self.index];
        slot.state = State::Pending { fence };
        self.released = true;
        Ok(())
    }
}
impl Drop for ExportLease {
    fn drop(&mut self) {
        if !self.released {
            let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            if matches!(inner.slots[self.index].state, State::Leased) {
                inner.slots[self.index].state = State::Quarantined;
            }
        }
    }
}

/// An external consumer import, independent of the producer's process and pool.
/// Keep the texture intact and submit its final use before calling `release`.
/// Dropping schedules native cleanup after the final submitted consumer work.
/// Keep the application-owned queue alive until completion or explicit shutdown.
pub struct ConsumerFrame {
    queue: wgpu::Queue,
    resources: Option<ConsumerResources>,
    info: FrameInfo,
}
impl ConsumerFrame {
    /// Submits the explicit producer wait and external ownership acquire.
    ///
    /// # Safety
    /// The descriptor must come from a trusted producer on the same physical
    /// device. The producer must retain storage until release or abandonment.
    /// Serialize host queue submissions during acquire/release. Retain the
    /// application-owned queue until completion or explicit shutdown.
    /// Do not destroy the device or texture. Never submit texture clones after
    /// release or abandonment.
    pub unsafe fn acquire(
        descriptor: FrameDescriptor,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self> {
        // Do not hold HAL guards while a submission can drive user callbacks.
        let hal = unsafe { device.as_hal::<Vulkan>() }
            .ok_or_else(|| Error::unsupported("missing Vulkan consumer"))?;
        if !hal
            .enabled_device_extensions()
            .contains(&ash::khr::external_semaphore_fd::NAME)
        {
            return Err(Error::unsupported(
                "consumer lacks external semaphore FD extension",
            ));
        }
        let info = descriptor.info;
        let texture = unsafe {
            vulkan::import_fd(
                device,
                descriptor.dmabuf.as_fd(),
                info.width,
                info.height,
                info.stride,
                info.offset,
                info.fourcc,
                info.modifier,
            )
        }?
        .0;
        let raw = hal.raw_device().clone();
        let wait = semaphore(&raw, false)?;
        // Keep the wait semaphore guarded if the second allocation fails.
        let signal = match semaphore(&raw, true) {
            Ok(signal) => signal,
            Err(error) => {
                unsafe { raw.destroy_semaphore(wait, None) };
                return Err(error);
            }
        };
        let resources = ConsumerResources {
            device: device.clone(),
            texture,
            wait,
            signal,
            native: Some(NativeSemaphores { raw, wait, signal }),
            uncertain: false,
            completed: Arc::new(AtomicBool::new(false)),
        };
        let api = ash::khr::external_semaphore_fd::Device::new(
            hal.shared_instance().raw_instance(),
            hal.raw_device(),
        );
        unsafe { descriptor.acquire.import(&api, resources.wait) }?;
        drop(hal);
        // Match import_fd's initial GENERAL state. Tracking the texture in the
        // same submission keeps it alive through the separate raw barrier, even
        // when the frame is abandoned before normal sampling/copy work.
        let mut transition = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("retain acquired DMA-BUF"),
        });
        transition.transition_resources(
            std::iter::empty(),
            std::iter::once(wgpu::TextureTransition {
                texture: &resources.texture,
                selector: None,
                state: wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_SRC,
            }),
        );
        let ownership = vulkan::ownership_command(device, &resources.texture, true, false)?;
        let commands = [transition.finish(), ownership];
        let mut imported = Self {
            queue: queue.clone(),
            resources: Some(resources),
            info,
        };
        let staged = StagedSemaphores {
            queue,
            wait: imported.resources.as_ref().unwrap().wait,
            signal: vk::Semaphore::null(),
        };
        {
            let queue_hal = unsafe { queue.as_hal::<Vulkan>() }
                .ok_or_else(|| Error::unsupported("missing Vulkan consumer queue"))?;
            queue_hal.add_wait_semaphore(staged.wait, None, vk::PipelineStageFlags::ALL_COMMANDS);
        }
        imported.resources.as_mut().unwrap().uncertain = true;
        let submitted = queue.submit(commands);
        drop(staged);
        imported.resources.as_mut().unwrap().uncertain = false;
        if submitted.is_none() {
            return Err(Error::new(
                ErrorKind::RecoveryRequired,
                "consumer acquire did not start; abandon this device",
            ));
        }
        // The descriptor's duplicate DMA-BUF FD closes here; Vulkan owns its own import.
        Ok(imported)
    }
    pub fn info(&self) -> FrameInfo {
        self.info
    }
    pub fn texture(&self) -> &wgpu::Texture {
        &self.resources.as_ref().expect("active import").texture
    }
    /// Submits ownership release and exports a consumer sync_file. Storage stays
    /// unavailable until that fence signals and the pool reclaims it.
    pub fn release(mut self) -> Result<ReleasedFrame> {
        let resources = self.resources.as_mut().ok_or("import already released")?;
        let hal = unsafe { resources.device.as_hal::<Vulkan>() }
            .ok_or_else(|| Error::unsupported("missing Vulkan consumer"))?;
        let api = ash::khr::external_semaphore_fd::Device::new(
            hal.shared_instance().raw_instance(),
            hal.raw_device(),
        );
        drop(hal);
        // Normalize WGPU's tracked layout before the raw ownership release.
        let mut transition =
            resources
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("prepare consumer release"),
                });
        transition.transition_resources(
            std::iter::empty(),
            std::iter::once(wgpu::TextureTransition {
                texture: &resources.texture,
                selector: None,
                state: wgpu::TextureUses::RESOURCE,
            }),
        );
        let ownership = vulkan::release_command(&resources.device, &resources.texture)?;
        let commands = [transition.finish(), ownership];
        let staged = StagedSemaphores {
            queue: &self.queue,
            wait: vk::Semaphore::null(),
            signal: resources.signal,
        };
        {
            let queue_hal = unsafe { self.queue.as_hal::<Vulkan>() }
                .ok_or_else(|| Error::unsupported("missing Vulkan consumer queue"))?;
            queue_hal.add_signal_semaphore(resources.signal, None);
        }
        resources.uncertain = true;
        let submitted = self.queue.submit(commands);
        drop(staged);
        resources.uncertain = false;
        if submitted.is_none() {
            return Err(Error::new(
                ErrorKind::RecoveryRequired,
                "consumer release did not start; abandon this device",
            ));
        }
        let fence = unsafe { SyncFile::export(&api, resources.signal) }?;
        // Export must finish before the callback can destroy its semaphore,
        // including when another thread services this device concurrently.
        retire_consumer(&self.queue, resources);
        let resources = self.resources.take().ok_or("missing consumer resources")?;
        Ok(ReleasedFrame {
            fence,
            resources: Some(resources),
        })
    }
}
impl Drop for ConsumerFrame {
    fn drop(&mut self) {
        if let Some(mut resources) = self.resources.take() {
            retire_consumer(&self.queue, &mut resources);
        }
    }
}

/// Retains imported Vulkan objects until the release submission completes.
/// Poll the consumer device to run callbacks; `reclaim` never waits.
/// Dropping before completion is nonblocking: WGPU retains tracked textures and
/// the queue callback retains only native semaphore handles.
pub struct ReleasedFrame {
    fence: SyncFile,
    resources: Option<ConsumerResources>,
}
impl ReleasedFrame {
    pub fn fence(&self) -> &SyncFile {
        &self.fence
    }
    pub fn reclaim(&mut self) -> bool {
        if self
            .resources
            .as_ref()
            .is_some_and(|r| r.completed.load(Ordering::Acquire))
        {
            self.resources.take();
        }
        self.resources.is_none()
    }
}

impl Drop for ReleasedFrame {
    fn drop(&mut self) {
        // Release our import before closing the fence, as on explicit reclaim.
        // Submitted work and the queue callback own their remaining lifetimes.
        drop(self.resources.take());
    }
}

/// A same-process lease uses the same consumer import and release implementation.
pub struct ImportedLease {
    lease: Option<ExportLease>,
    imported: Option<ConsumerFrame>,
}
impl ImportedLease {
    pub fn info(&self) -> FrameInfo {
        self.imported.as_ref().expect("active import").info()
    }
    pub fn texture(&self) -> &wgpu::Texture {
        self.imported.as_ref().expect("active import").texture()
    }
    pub fn release(mut self) -> Result<SyncFile> {
        let released = self.imported.take().ok_or("missing import")?.release()?;
        let returned = released.fence.try_clone()?;
        self.lease
            .as_mut()
            .ok_or("missing storage lease")?
            .finish(released.fence.try_clone()?)?;
        Ok(returned)
    }
}
impl Drop for ImportedLease {
    fn drop(&mut self) {
        // Dropping the consumer schedules local retirement. The storage lease
        // separately quarantines the slot; an absent release cannot enable reuse.
        self.imported.take();
    }
}

#[cfg(test)]
mod tests;
