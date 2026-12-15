//! Linux-only Vulkan allocation boundary. No production unsafe export API is added.
//! WGPU owns the logical device and queue; this module owns only image/memory/FD.
use super::Result;
use ash::vk;
use std::{
    os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd},
    time::Duration,
};
use wgpu::hal::api::Vulkan;

pub fn wait(device: &wgpu::Device, submission: wgpu::SubmissionIndex) -> Result<()> {
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(5)),
    })?;
    Ok(())
}

pub struct Allocation {
    device: wgpu::Device,
    raw: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    fd: Option<OwnedFd>,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
    initialized: bool,
    busy: bool,
    pub completed: u32,
}

impl Allocation {
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Result<Self> {
        let hal = unsafe { device.as_hal::<Vulkan>() }.ok_or("missing Vulkan producer")?;
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        for extension in [
            ash::khr::external_memory_fd::NAME,
            ash::ext::external_memory_dma_buf::NAME,
            ash::ext::image_drm_format_modifier::NAME,
        ] {
            if !hal.enabled_device_extensions().contains(&extension) {
                return Err(format!("WGPU device did not enable {extension:?}").into());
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
        let features = external_properties
            .external_memory_properties
            .external_memory_features;
        if !features.contains(
            vk::ExternalMemoryFeatureFlags::EXPORTABLE | vk::ExternalMemoryFeatureFlags::IMPORTABLE,
        ) || width > max_extent.width
            || height > max_extent.height
        {
            return Err("linear BGRA8 DMA-BUF export/import is unsupported at this extent".into());
        }
        println!("native_external_features={features:?} modifier=LINEAR dedicated=true");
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
        // Construct the guard before fallible allocation steps, so partial setup is freed.
        let mut allocation = Self {
            device: device.clone(),
            raw,
            image,
            memory: vk::DeviceMemory::null(),
            fd: None,
            width,
            height,
            stride: 0,
            offset: 0,
            initialized: false,
            busy: false,
            completed: 0,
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
            .ok_or("no device-local export memory type")?;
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
        allocation.stride = layout.row_pitch.try_into()?;
        allocation.offset = layout.offset.try_into()?;
        let fd_api = ash::khr::external_memory_fd::Device::new(instance, &allocation.raw);
        let fd = unsafe {
            fd_api.get_memory_fd(
                &vk::MemoryGetFdInfoKHR::default()
                    .memory(allocation.memory)
                    .handle_type(handle),
            )
        }?;
        allocation.fd = Some(unsafe { OwnedFd::from_raw_fd(fd) });
        println!(
            "native_allocation_bytes={} stride={} offset={}",
            requirements.size, allocation.stride, allocation.offset
        );
        Ok(allocation)
    }

    pub fn reusable(&self) -> bool {
        !self.busy
    }

    pub fn publish<'a>(
        &'a mut self,
        queue: &wgpu::Queue,
        source: &wgpu::Texture,
    ) -> Result<Lease<'a>> {
        if self.busy {
            return Err("export allocation is leased; reuse denied".into());
        }
        if source.format() != wgpu::TextureFormat::Bgra8Unorm
            || source.width() != self.width
            || source.height() != self.height
        {
            return Err("export source must match BGRA8 extent".into());
        }
        let hal = unsafe { self.device.as_hal::<Vulkan>() }.ok_or("missing Vulkan producer")?;
        let source_hal = unsafe { source.as_hal::<Vulkan>() }.ok_or("missing Vulkan source")?;
        let family = hal.queue_family_index();
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        let acquire = vk::ImageMemoryBarrier::default()
            .image(self.image)
            .subresource_range(range)
            .old_layout(if self.initialized {
                vk::ImageLayout::GENERAL
            } else {
                vk::ImageLayout::UNDEFINED
            })
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .src_queue_family_index(if self.initialized {
                vk::QUEUE_FAMILY_EXTERNAL
            } else {
                vk::QUEUE_FAMILY_IGNORED
            })
            .dst_queue_family_index(if self.initialized {
                family
            } else {
                vk::QUEUE_FAMILY_IGNORED
            })
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
        let release = vk::ImageMemoryBarrier::default()
            .image(self.image)
            .subresource_range(range)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(family)
            .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE);
        let mut transition = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("prepare WGPU export source"),
            });
        transition.transition_resources(
            std::iter::empty(),
            std::iter::once(wgpu::TextureTransition {
                texture: source,
                selector: None,
                state: wgpu::TextureUses::COPY_SRC,
            }),
        );
        queue.submit([transition.finish()]);
        // WGPU 30 forbids tracked and raw encoding in the same encoder.
        // Queue order preserves this tracked COPY_SRC transition for the raw copy.
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("copy glyphon to exportable native image"),
            });
        let mut encoded = false;
        unsafe {
            encoder.as_hal_mut::<Vulkan, _, _>(|encoder| {
                if let Some(encoder) = encoder {
                    let command = encoder.raw_handle();
                    self.raw.cmd_pipeline_barrier(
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
                            width: self.width,
                            height: self.height,
                            depth: 1,
                        });
                    self.raw.cmd_copy_image(
                        command,
                        source_hal.raw_handle(),
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        self.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[region],
                    );
                    self.raw.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[release],
                    );
                    encoded = true;
                }
            });
        }
        if !encoded {
            return Err("cannot encode native export".into());
        }
        drop(source_hal);
        drop(hal);
        self.busy = true;
        let submission = queue.submit([encoder.finish()]);
        // A completed WGPU fence is the producer-ready event. No implicit DMA-BUF sync is assumed.
        wait(&self.device, submission)?;
        self.initialized = true;
        Ok(Lease { allocation: self })
    }
}

pub struct Lease<'a> {
    allocation: &'a mut Allocation,
}
impl Lease<'_> {
    pub fn import(&self, device: &wgpu::Device) -> Result<wgpu::Texture> {
        let allocation = &self.allocation;
        let fd: BorrowedFd<'_> = allocation.fd.as_ref().ok_or("missing export fd")?.as_fd();
        Ok(super::vulkan::import_fd(
            device,
            fd,
            allocation.width,
            allocation.height,
            allocation.stride,
            allocation.offset,
            u32::from_le_bytes(*b"AR24"),
            0,
        )?
        .0)
    }
    pub fn reusable(&self) -> bool {
        self.allocation.reusable()
    }
    pub fn release(
        self,
        consumer: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: wgpu::Texture,
    ) -> Result<()> {
        let release = super::vulkan::ownership_external(consumer, queue, &texture, false)?;
        wait(consumer, release)?;
        // Drop the consumer's imported memory and FD before permitting storage reuse.
        texture.destroy();
        drop(texture);
        consumer.poll(wgpu::PollType::Poll)?;
        self.allocation.busy = false;
        self.allocation.completed += 1;
        Ok(())
    }
}
// Dropping a lease without release leaves the slot busy: failures cannot silently permit reuse.
impl Drop for Allocation {
    fn drop(&mut self) {
        // Probe-only cleanup: callers finish both devices before freeing exported storage.
        unsafe {
            let _ = self.raw.device_wait_idle();
            self.raw.destroy_image(self.image, None);
            if self.memory != vk::DeviceMemory::null() {
                self.raw.free_memory(self.memory, None);
            }
        }
    }
}
