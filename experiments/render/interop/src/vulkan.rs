//! Backend-specific import, not an export API for ordinary WGPU textures.
//! Ordinary WGPU Vulkan textures use allocator-managed memory, without external
//! image creation or export allocation flags. A raw VkImage is not a DMA-BUF.
//! Same-device Texture clones are usable by another compositor, but cannot cross
//! devices or processes. External export needs explicitly exportable allocation,
//! format/modifier negotiation, queue ownership and producer/consumer completion.
//! The native export probe uses this importer on an independent logical device.
use super::Result;
use ash::vk;
use std::{
    os::{fd::BorrowedFd, unix::fs::MetadataExt},
    path::Path,
};
use terminal_engine::GpuDmabufLease;
use wgpu::hal::api::Vulkan;

pub async fn device(node: &Path) -> Result<(wgpu::Device, wgpu::Queue)> {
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
            let hal = unsafe { adapter.as_hal::<Vulkan>() }.ok_or("missing Vulkan adapter")?;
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
        if !matches {
            continue;
        }
        let feature = wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
        if !adapter.features().contains(feature) {
            return Err(format!("matching adapter lacks DMA-BUF import: {info:?}").into());
        }
        println!(
            "vulkan_adapter={info:?} render_node={} dev_t={expected}",
            node.display()
        );
        return Ok(adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("real terminal DMA-BUF consumer"),
                required_features: feature,
                ..Default::default()
            })
            .await?);
    }
    Err(format!("no hardware Vulkan adapter matches {}", node.display()).into())
}

pub fn import(
    device: &wgpu::Device,
    frame: &GpuDmabufLease,
) -> Result<(wgpu::Texture, vk::ExternalMemoryFeatureFlags)> {
    import_fd(
        device,
        frame.fd(),
        frame.width,
        frame.height,
        frame.stride,
        frame.offset,
        frame.fourcc,
        frame.modifier,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn import_fd(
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
        return Err("expected single-plane linear ARGB8888".into());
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
        format: desc.format,
        usage: initial,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let hal = unsafe { device.as_hal::<Vulkan>() }.ok_or("missing Vulkan device")?;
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
        return Err("driver cannot import this external format and extent".into());
    }
    // The producer fence has completed. This dedicated import owns a duplicate FD;
    // the original storage lease remains retained by the caller until release completes.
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
        unsafe { device.create_texture_from_hal::<Vulkan>(raw, &desc, initial) },
        external_props
            .external_memory_properties
            .external_memory_features,
    ))
}

pub fn ownership(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    acquire: bool,
) -> Result<wgpu::SubmissionIndex> {
    ownership_impl(device, queue, texture, acquire, true)
}

pub fn ownership_external(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    acquire: bool,
) -> Result<wgpu::SubmissionIndex> {
    ownership_impl(device, queue, texture, acquire, false)
}

fn ownership_impl(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    acquire: bool,
    allow_foreign: bool,
) -> Result<wgpu::SubmissionIndex> {
    let hal = unsafe { device.as_hal::<Vulkan>() }.ok_or("missing Vulkan device")?;
    let texture_hal = unsafe { texture.as_hal::<Vulkan>() }.ok_or("missing imported texture")?;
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
        return Err("cannot record Vulkan ownership barrier".into());
    }
    drop(texture_hal);
    drop(hal);
    Ok(queue.submit([encoder.finish()]))
}
