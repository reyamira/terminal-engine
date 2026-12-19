//! Backend-specific import, not an export API for ordinary WGPU textures.
//! Ordinary WGPU Vulkan textures use allocator-managed memory, without external
//! image creation or export allocation flags. A raw VkImage is not a DMA-BUF.
//! Same-device Texture clones are usable by another compositor, but cannot cross
//! devices or processes. External export needs explicitly exportable allocation,
//! format/modifier negotiation, queue ownership and producer/consumer completion.
//! The native export probe uses this importer on an independent logical device.
use super::{Error, ErrorKind, Result};
use ash::vk;
use std::{
    os::{fd::BorrowedFd, unix::fs::MetadataExt},
    path::Path,
};
use wgpu::hal::api::Vulkan;

/// Stable identity across Vulkan instances and processes.
pub fn device_uuid(device: &wgpu::Device) -> Result<[u8; 16]> {
    let hal = unsafe { device.as_hal::<Vulkan>() }
        .ok_or_else(|| Error::unsupported("missing Vulkan device"))?;
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
    unsafe {
        hal.shared_instance()
            .raw_instance()
            .get_physical_device_properties2(hal.raw_physical_device(), &mut props);
    }
    Ok(id.device_uuid)
}
pub async fn device(node: &Path) -> Result<(wgpu::Device, wgpu::Queue)> {
    device_impl(node, false).await
}

/// Creates a Vulkan device with sync_file import/export enabled through WGPU HAL.
pub async fn explicit_sync_device(node: &Path) -> Result<(wgpu::Device, wgpu::Queue)> {
    device_impl(node, true).await
}

/// Select the hardware Vulkan adapter for this exact Linux DRM render node.
pub async fn adapter(node: &Path) -> Result<wgpu::Adapter> {
    let expected = std::fs::metadata(node)?.rdev();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        flags: wgpu::InstanceFlags::default().with_env(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    for adapter in instance.enumerate_adapters(wgpu::Backends::VULKAN).await {
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            continue;
        }
        // Match Linux dev_t, not adapter name or ordering, on this multi-GPU machine.
        let matches = {
            let hal = unsafe { adapter.as_hal::<Vulkan>() }
                .ok_or_else(|| Error::unsupported("missing Vulkan adapter"))?;
            let raw = hal.shared_instance().raw_instance();
            let physical = hal.raw_physical_device();
            let extensions = unsafe { raw.enumerate_device_extension_properties(physical) }?;
            if !extensions
                .iter()
                .any(|e| e.extension_name_as_c_str() == Ok(ash::ext::physical_device_drm::NAME))
            {
                continue;
            }
            let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
            let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
            unsafe { raw.get_physical_device_properties2(physical, &mut properties) };
            drm.has_render != 0
                && libc::makedev(drm.render_major as u32, drm.render_minor as u32) == expected
        };
        if matches {
            return Ok(adapter);
        }
    }
    Err(Error::unsupported(format!(
        "no hardware Vulkan adapter matches {}",
        node.display()
    )))
}

async fn device_impl(node: &Path, explicit_sync: bool) -> Result<(wgpu::Device, wgpu::Queue)> {
    let adapter = adapter(node).await?;
    {
        let hal = unsafe { adapter.as_hal::<Vulkan>() }
            .ok_or_else(|| Error::unsupported("missing Vulkan adapter"))?;
        let capabilities = hal.physical_device_capabilities();
        if [
            ash::khr::external_memory_fd::NAME,
            ash::ext::external_memory_dma_buf::NAME,
            ash::ext::image_drm_format_modifier::NAME,
        ]
        .iter()
        .any(|&extension| !capabilities.supports_extension(extension))
        {
            return Err(Error::unsupported(format!(
                "matching adapter lacks DMA-BUF import extensions: {:?}",
                adapter.get_info()
            )));
        }
    }
    let descriptor = wgpu::DeviceDescriptor {
        label: Some("explicit-sync Vulkan DMA-BUF device"),
        // The transport creates its own device. Avoid reserving game-sized
        // allocation blocks for small compositor images.
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..Default::default()
    };
    if !explicit_sync {
        return Ok(adapter.request_device(&descriptor).await?);
    }
    let opened = {
        let hal = unsafe { adapter.as_hal::<Vulkan>() }
            .ok_or_else(|| Error::unsupported("missing Vulkan adapter"))?;
        let extension = ash::khr::external_semaphore_fd::NAME;
        if !hal
            .physical_device_capabilities()
            .supports_extension(extension)
        {
            return Err(Error::unsupported(
                "matching adapter lacks VK_KHR_external_semaphore_fd",
            ));
        }
        let info = vk::PhysicalDeviceExternalSemaphoreInfo::default()
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        let mut properties = vk::ExternalSemaphoreProperties::default();
        unsafe {
            hal.shared_instance()
                .raw_instance()
                .get_physical_device_external_semaphore_properties(
                    hal.raw_physical_device(),
                    &info,
                    &mut properties,
                );
        }
        if !properties.external_semaphore_features.contains(
            vk::ExternalSemaphoreFeatureFlags::IMPORTABLE
                | vk::ExternalSemaphoreFeatureFlags::EXPORTABLE,
        ) {
            return Err(Error::unsupported(
                "matching adapter cannot import/export sync_file semaphores",
            ));
        }
        // Add the extension before vkCreateDevice, retaining all HAL features.
        unsafe {
            hal.open_with_callback(
                descriptor.required_features,
                &descriptor.required_limits,
                &descriptor.memory_hints,
                Some(Box::new(move |args| {
                    if !args.extensions.contains(&extension) {
                        args.extensions.push(extension);
                    }
                })),
            )
        }?
    };
    Ok(unsafe { adapter.create_device_from_hal::<Vulkan>(opened, &descriptor) }?)
}

/// Imports storage only; this does not wait for producer work or acquire ownership.
///
/// # Safety
/// `fd` and its metadata must describe initialized single-plane AR24 storage
/// compatible with this physical device. Retain producer storage until consumer
/// release completion. Gate all GPU reads on the producer fence and ownership acquire.
#[allow(clippy::too_many_arguments)]
pub unsafe fn import_fd(
    device: &wgpu::Device,
    fd: BorrowedFd<'_>,
    width: u32,
    height: u32,
    stride: u32,
    offset: u32,
    fourcc: u32,
    modifier_value: u64,
) -> Result<(wgpu::Texture, vk::ExternalMemoryFeatureFlags)> {
    if fourcc != u32::from_le_bytes(*b"AR24") || modifier_value != 0 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected single-plane linear ARGB8888",
        ));
    }
    let limit = device.limits().max_texture_dimension_2d;
    if width == 0
        || height == 0
        || width > limit
        || height > limit
        || u64::from(stride) < u64::from(width) * 4
        || stride % 4 != 0
        || offset % 4 != 0
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "invalid external frame extent or stride",
        ));
    }
    let minimum = u64::from(offset)
        .checked_add(u64::from(stride) * u64::from(height))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::LimitExceeded,
                "external frame storage size overflow",
            )
        })?;
    let stat = rustix::fs::fstat(fd)?;
    if stat.st_size > 0 && (stat.st_size as u64) < minimum {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "external frame allocation is undersized",
        ));
    }
    if rustix::fs::seek(fd, rustix::fs::SeekFrom::End(0))? < minimum {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "external DMA-BUF allocation is undersized",
        ));
    }
    let desc = wgpu::TextureDescriptor {
        label: Some("terminal exported DMA-BUF"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    // This exact WGPU version maps the combined initial state to Vulkan GENERAL.
    let initial = wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_SRC;
    let hal_desc = wgpu::hal::TextureDescriptor {
        label: desc.label,
        size: desc.size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: desc.dimension,
        texture_binding_view_dimension: desc.texture_binding_view_dimension,
        format: desc.format,
        usage: initial,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let hal = unsafe { device.as_hal::<Vulkan>() }
        .ok_or_else(|| Error::unsupported("missing Vulkan device"))?;
    let mut modifier = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(modifier_value)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(vk::Format::B8G8R8A8_UNORM)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::SAMPLED)
        .push_next(&mut modifier)
        .push_next(&mut external);
    let mut external_props = vk::ExternalImageFormatProperties::default();
    let mut props = vk::ImageFormatProperties2::default().push_next(&mut external_props);
    unsafe {
        hal.shared_instance()
            .raw_instance()
            .get_physical_device_image_format_properties2(
                hal.raw_physical_device(),
                &info,
                &mut props,
            )
    }?;
    if width > props.image_format_properties.max_extent.width
        || height > props.image_format_properties.max_extent.height
        || !external_props
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
    {
        return Err(Error::unsupported(
            "driver cannot import this external format and extent",
        ));
    }
    // Import owns a duplicate FD. The caller retains storage and establishes
    // producer synchronization before any consumer GPU use.
    let raw = unsafe {
        hal.texture_from_dmabuf_fd(
            fd.try_clone_to_owned()?,
            &hal_desc,
            modifier_value,
            u64::from(stride),
            u64::from(offset),
        )
    }?;
    drop(hal);
    Ok((
        unsafe { device.create_texture_from_hal::<Vulkan>(raw, &desc, initial, true) },
        external_props
            .external_memory_properties
            .external_memory_features,
    ))
}

/// The submission index is absent if the queue did not start the submission.
///
/// # Safety
/// All handles must share a device. The texture must be an external import in
/// GENERAL layout for acquire, or shader-read-only layout for release. Match the
/// producer's external queue family and fence every cross-device ownership handoff.
pub unsafe fn ownership(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    acquire: bool,
) -> Result<Option<wgpu::SubmissionIndex>> {
    Ok(queue.submit([ownership_command(device, texture, acquire, true)?]))
}

/// Uses QUEUE_FAMILY_EXTERNAL rather than QUEUE_FAMILY_FOREIGN_EXT.
///
/// The submission index is absent if the queue did not start the submission.
///
/// # Safety
/// The same requirements as `ownership` apply.
pub unsafe fn ownership_external(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    acquire: bool,
) -> Result<Option<wgpu::SubmissionIndex>> {
    Ok(queue.submit([ownership_command(device, texture, acquire, false)?]))
}

pub(crate) fn release_command(
    device: &wgpu::Device,
    texture: &wgpu::Texture,
) -> Result<wgpu::CommandBuffer> {
    ownership_command(device, texture, false, false)
}

pub(crate) fn ownership_command(
    device: &wgpu::Device,
    texture: &wgpu::Texture,
    acquire: bool,
    allow_foreign: bool,
) -> Result<wgpu::CommandBuffer> {
    let hal = unsafe { device.as_hal::<Vulkan>() }
        .ok_or_else(|| Error::unsupported("missing Vulkan device"))?;
    let texture_hal = unsafe { texture.as_hal::<Vulkan>() }
        .ok_or_else(|| Error::unsupported("missing imported texture"))?;
    let foreign = allow_foreign
        && hal
            .enabled_device_extensions()
            .contains(&ash::ext::queue_family_foreign::NAME);
    let external = if foreign {
        vk::QUEUE_FAMILY_FOREIGN_EXT
    } else {
        vk::QUEUE_FAMILY_EXTERNAL
    };
    let family = hal.queue_family_index();
    let range = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
    let barrier = vk::ImageMemoryBarrier::default()
        .image(unsafe { texture_hal.raw_handle() })
        .subresource_range(range)
        .src_access_mask(if acquire {
            vk::AccessFlags::empty()
        } else {
            vk::AccessFlags::SHADER_READ
        })
        .dst_access_mask(if acquire {
            vk::AccessFlags::SHADER_READ
        } else {
            vk::AccessFlags::empty()
        })
        .old_layout(if acquire {
            vk::ImageLayout::GENERAL
        } else {
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        })
        .new_layout(vk::ImageLayout::GENERAL)
        .src_queue_family_index(if acquire { external } else { family })
        .dst_queue_family_index(if acquire { family } else { external });
    drop(texture_hal);
    let memory = vk::MemoryBarrier::default()
        .src_access_mask(if acquire {
            vk::AccessFlags::MEMORY_WRITE
        } else {
            vk::AccessFlags::SHADER_READ
        })
        .dst_access_mask(if acquire {
            vk::AccessFlags::SHADER_READ
        } else {
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE
        });
    let src = if acquire {
        if foreign {
            vk::PipelineStageFlags::TOP_OF_PIPE
        } else {
            vk::PipelineStageFlags::ALL_COMMANDS
        }
    } else {
        vk::PipelineStageFlags::FRAGMENT_SHADER
    };
    let dst = if acquire {
        vk::PipelineStageFlags::FRAGMENT_SHADER
    } else if foreign {
        vk::PipelineStageFlags::BOTTOM_OF_PIPE
    } else {
        vk::PipelineStageFlags::ALL_COMMANDS
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("external DMA-BUF ownership"),
    });
    let mut encoded = false;
    // This dedicated encoder has no conflicting tracked work. The imported image
    // is initialized in GENERAL; after final release it is never used by WGPU again.
    unsafe {
        encoder.as_hal_mut::<Vulkan, _, _>(|raw| {
            if let Some(raw) = raw {
                hal.raw_device().cmd_pipeline_barrier(
                    raw.raw_handle(),
                    src,
                    dst,
                    vk::DependencyFlags::empty(),
                    if foreign {
                        &[]
                    } else {
                        std::slice::from_ref(&memory)
                    },
                    &[],
                    std::slice::from_ref(&barrier),
                );
                encoded = true;
            }
        });
    }
    if !encoded {
        return Err(Error::unsupported("cannot record Vulkan ownership barrier"));
    }
    drop(hal);
    Ok(encoder.finish())
}
