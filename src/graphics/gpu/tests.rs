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
fn failed_ready_batch_releases_only_unpublished_guards() {
    use std::rc::Rc;

    for fail_at in [Some(2), Some(3), None] {
        let published = Rc::new(());
        let retired = Rc::new(());
        let completed = Rc::new(());
        let mut leases = BTreeMap::from([(0, published.clone()), (99, retired.clone())]);
        let mut pending = VecDeque::from([1, 2, 3]);
        let result = ready_batch(
            &mut leases,
            |leases, ready| {
                while let Some((sequence, lease)) = pop_ready_front(&mut pending, |sequence| {
                    if Some(*sequence) == fail_at {
                        Err("controlled later batch error".into())
                    } else {
                        Ok(Some(completed.clone()))
                    }
                })? {
                    ready.push(sequence);
                    leases.insert(sequence, lease);
                }
                Err("controlled later batch error".into())
            },
            |leases, ready| {
                for sequence in ready {
                    leases.remove(&sequence);
                }
            },
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "controlled later batch error"
        );
        assert_eq!(pending.front(), fail_at.as_ref());
        assert_eq!(leases.keys().copied().collect::<Vec<_>>(), [0, 99]);
        assert_eq!(Rc::strong_count(&published), 2);
        assert_eq!(Rc::strong_count(&retired), 2);
        assert_eq!(Rc::strong_count(&completed), 1);
    }
}

#[test]
fn successful_ready_batch_keeps_consumer_guards() -> Result<()> {
    use std::rc::Rc;

    let guard = Rc::new(());
    let mut leases = BTreeMap::new();
    let ready = ready_batch(
        &mut leases,
        |leases, ready| {
            ready.push(1);
            leases.insert(1, guard.clone());
            Ok(())
        },
        |_, _| panic!("successful delivery must retain its consumer guard"),
    )?;
    assert_eq!(ready, [1]);
    assert_eq!(Rc::strong_count(&guard), 2);
    leases.remove(&ready[0]);
    assert_eq!(Rc::strong_count(&guard), 1);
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
        .unwrap_err()
        .to_string();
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
    assert!(std::fs::File::from(retained_fd).metadata()?.len() > 0);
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
    assert!(std::fs::File::from(frame.fd.try_clone()?).metadata()?.len() > 0);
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
    let mut first = GpuProducer::new(&node, &GpuFontOptions::default(), ExportOptions::default())?;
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
    let mut fresh = GpuProducer::new(&node, &GpuFontOptions::default(), ExportOptions::default())?;
    let mut fresh_session = hardware_session(&fresh, b"fresh display")?;
    fresh.attach(6, true)?;
    export_hardware_frame(&mut fresh, &mut fresh_session, 6, 1)?;
    fresh.retire(6)?;
    fresh.close()?;
    Ok(())
}
