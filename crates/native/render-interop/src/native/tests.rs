use super::*;
use std::{path::PathBuf, time::Duration};

// Real queue ordering and native lifetimes cannot be proved with a mocked fence.
// Opt in on a render node with DMA-BUF and SYNC_FD support; no display is used.
#[test]
#[ignore = "requires a Linux Vulkan render node with explicit synchronization"]
fn vulkan_nonblocking_retirement() -> Result<()> {
    let node = PathBuf::from(
        std::env::var_os("GIZMO_DRM_RENDER_NODE").unwrap_or_else(|| "/dev/dri/renderD128".into()),
    );
    let (producer, producer_queue) = pollster::block_on(vulkan::explicit_sync_device(&node))?;
    let (consumer, consumer_queue) = pollster::block_on(vulkan::explicit_sync_device(&node))?;
    let timeout = Duration::from_secs(2);
    let source = producer.create_texture(&wgpu::TextureDescriptor {
        label: Some("retirement proof source"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    producer_queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &source,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &[0u8; 64],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(16),
            rows_per_image: Some(4),
        },
        source.size(),
    );
    let mut pool = unsafe { ExportPool::new(&producer, &producer_queue, 4, 4, 1) }?;

    // Drop every ReleasedFrame before servicing its callback. Six complete
    // cycles must destroy semaphores and reuse the same bounded storage slot.
    for revision in 1..=6 {
        let lease = unsafe { pool.try_publish(&source, revision) }?.expect("available slot");
        let frame =
            unsafe { ConsumerFrame::acquire(lease.descriptor()?, &consumer, &consumer_queue) }?;
        let released = frame.release()?;
        let completed = released.resources.as_ref().unwrap().completed.clone();
        let fence = released.fence().try_clone()?;
        drop(released);
        assert!(
            !completed.load(Ordering::Acquire),
            "drop ran completion synchronously"
        );
        unsafe { lease.release_after(fence) }?;
        shutdown(&consumer, timeout)?;
        assert!(
            completed.load(Ordering::Acquire),
            "native semaphore cleanup did not run"
        );
        assert_eq!(pool.reclaim()?, 1);
        assert_eq!(pool.stats()?.available, 1);
    }
    assert_eq!(pool.stats()?.reuses, 5);

    // Simulate logical device loss after acquisition completes. Rejected release
    // encoding must still retire the earlier acquire and quarantine storage.
    let (stopped, stopped_queue) = pollster::block_on(vulkan::explicit_sync_device(&node))?;
    let mut failed_pool = unsafe { ExportPool::new(&producer, &producer_queue, 4, 4, 1) }?;
    let lease = unsafe { failed_pool.try_publish(&source, 1) }?.expect("available slot");
    let imported = unsafe { lease.acquire(&stopped, &stopped_queue) }?;
    let completed = imported
        .imported
        .as_ref()
        .unwrap()
        .resources
        .as_ref()
        .unwrap()
        .completed
        .clone();
    shutdown(&stopped, timeout)?;
    stopped.destroy();
    let scope = stopped.push_error_scope(wgpu::ErrorFilter::Validation);
    assert!(imported.release().is_err());
    let _ = pollster::block_on(scope.pop());
    assert_eq!(failed_pool.stats()?.quarantined, 1);
    shutdown(&stopped, timeout)?;
    assert!(
        completed.load(Ordering::Acquire),
        "rejected release lost acquire cleanup"
    );
    drop(failed_pool);
    drop(stopped_queue);
    drop(stopped);

    // Abandonment must retain the raw acquire image and its wait semaphore,
    // without making storage reusable or synchronously polling the queue.
    let lease = unsafe { pool.try_publish(&source, 7) }?.expect("available slot");
    let imported = unsafe { lease.acquire(&consumer, &consumer_queue) }?;
    let completed = imported
        .imported
        .as_ref()
        .unwrap()
        .resources
        .as_ref()
        .unwrap()
        .completed
        .clone();
    drop(imported);
    assert!(!completed.load(Ordering::Acquire));
    assert_eq!(pool.stats()?.quarantined, 1);
    assert!(unsafe { pool.try_publish(&source, 8) }?.is_none());

    // A deterministic polling error must not be treated as GPU completion.
    // The producer index is deliberately beyond all consumer submissions.
    let mut wrong_index = None;
    for _ in 0..32 {
        wrong_index = producer_queue.submit([]);
    }
    assert!(matches!(
        consumer.poll(wgpu::PollType::Wait {
            submission_index: wrong_index,
            timeout: Some(Duration::ZERO),
        }),
        Err(wgpu::PollError::WrongSubmissionIndex(..))
    ));
    assert!(!completed.load(Ordering::Acquire));
    shutdown(&consumer, timeout)?;
    assert!(completed.load(Ordering::Acquire));
    drop(pool);

    // Complete acquisition first, then abandon it. WGPU must retain this late
    // callback even when no submission remains and no future poll occurs.
    let mut pool = unsafe { ExportPool::new(&producer, &producer_queue, 4, 4, 1) }?;
    let lease = unsafe { pool.try_publish(&source, 1) }?.expect("available slot");
    let imported = unsafe { lease.acquire(&consumer, &consumer_queue) }?;
    let completed = imported
        .imported
        .as_ref()
        .unwrap()
        .resources
        .as_ref()
        .unwrap()
        .completed
        .clone();
    shutdown(&consumer, timeout)?;
    drop(imported);
    assert!(!completed.load(Ordering::Acquire));
    drop(pool);
    drop(source);
    shutdown(&producer, timeout)?;
    drop(producer_queue);
    drop(producer);
    drop(consumer_queue);
    assert!(
        completed.load(Ordering::Acquire),
        "final queue drop lost a late callback"
    );
    drop(consumer);
    Ok(())
}
