use super::*;
use std::sync::atomic::AtomicUsize;
use terminal_engine::persistence::{Checkpoint, Metadata, Options};

fn attachment() -> (Driver, Worker, Arc<AtomicUsize>) {
    let key = SecretKey::from_bytes(&[7; 32]);
    let config = DriverConfig {
        target: DriverTarget::Direct {
            address: EndpointAddr::new(key.public()),
            network: Network::direct(key),
        },
        session: None,
        claim_writer: false,
    };
    let wakes = Arc::new(AtomicUsize::new(0));
    let counter = wakes.clone();
    let (driver, worker) = Driver::channels(
        config,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }),
    );
    (driver, worker, wakes)
}

fn checkpoint() -> Update {
    let mut source = terminal_engine::Session::replay(Default::default()).unwrap();
    source.feed(b"initial").unwrap();
    let cursor = Cursor {
        session: source.id(),
        sequence: 0,
    };
    let metadata = Metadata::capture(&source, 0);
    let bytes = Checkpoint::capture(&mut source, metadata, None, &Options::default())
        .unwrap()
        .into_bytes();
    Update {
        cursor,
        change: crate::Change::Full(bytes),
        exited: false,
        drained: false,
        exit_code: None,
    }
}

#[tokio::test]
async fn bounded_updates_preserve_contiguous_output_and_coalesce_wakes() {
    let (mut driver, worker, wakes) = attachment();
    let full = checkpoint();
    let mut next = full.clone();
    next.cursor.sequence = 1;
    next.change = crate::Change::Delta(vec![crate::Delta::Output(b"one".to_vec())]);
    assert!(worker.publish(full).await);
    assert!(worker.publish(next.clone()).await);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    next.cursor.sequence = 2;
    next.change = crate::Change::Delta(vec![crate::Delta::Output(b"two".to_vec())]);
    let publication = worker.publish(next);
    tokio::pin!(publication);
    tokio::select! {
        biased;
        _ = &mut publication => panic!("full transfer must apply backpressure"),
        _ = std::future::ready(()) => {},
    }
    assert_eq!(driver.service().unwrap(), SyncOutcome::Full);
    assert_eq!(driver.replica().cursor().unwrap().sequence, 1);
    assert!(publication.await);
    assert_eq!(wakes.load(Ordering::Relaxed), 2);
    assert_eq!(driver.service().unwrap(), SyncOutcome::Delta);
    assert_eq!(driver.replica().cursor().unwrap().sequence, 2);
}

#[tokio::test]
async fn queue_admission_preserves_ids_and_bounds_pending_evidence() {
    let (mut driver, mut worker, _) = attachment();
    assert_eq!(
        driver.input(DriverInput::Bytes(vec![1])),
        Err(DriverError::ReadOnly)
    );
    assert!(worker.publish(checkpoint()).await);
    driver.service().unwrap();
    worker.change(|status| {
        status.connection = ConnectionState::Connected;
        status.lease = LeaseState::Held;
    });
    let mut ids = Vec::new();
    for _ in 0..COMMAND_CAPACITY {
        ids.push(driver.input(DriverInput::Bytes(vec![1])).unwrap());
    }
    assert_eq!(
        driver.input(DriverInput::Bytes(vec![2])),
        Err(DriverError::QueueFull)
    );
    assert_eq!(driver.status().pending.len(), COMMAND_CAPACITY);
    let Command::Input(id, authority, _) = worker.commands.try_recv().unwrap() else {
        panic!("missing admitted input");
    };
    assert_eq!(id, ids[0]);
    worker.uncertain(id);
    worker.invalidate();
    worker.record_receipt(id, InputStatus::Unknown);
    assert_eq!(
        driver.status().pending[0],
        PendingInput {
            id,
            state: InputState::Uncertain
        }
    );
    // Receipt lookup and reader reconnect never need room in the evidence ledger.
    driver.reconnect().unwrap();
    assert_eq!(driver.status().pending[0].id, id);
    assert_eq!(
        driver.input(DriverInput::Bytes(vec![2])),
        Err(DriverError::ReadOnly)
    );
    worker.change(|status| status.lease = LeaseState::Held);
    assert!(
        !worker.authorized(authority),
        "a new grant must reject old queued input"
    );
}

#[tokio::test]
async fn cancellation_before_connect_completes_without_network_work() {
    let (mut driver, worker, _) = attachment();
    let completion = driver.shutdown_handle();
    driver.detach();
    assert!(!driver.finished());
    drop(driver);
    worker.run().await;
    completion.wait().await;
}

#[cfg(unix)]
async fn service_until(
    driver: &mut Driver,
    wake: &tokio::sync::Notify,
    ready: impl Fn(&Driver) -> bool,
) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let notified = wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            driver.service().unwrap();
            if ready(driver) {
                return;
            }
            notified.await;
        }
    })
    .await
    .expect("driver event deadline");
}

#[cfg(unix)]
#[tokio::test]
async fn competing_claim_stays_read_only_until_the_writer_releases() {
    let host = Arc::new(
        crate::Host::from_commands(&[vec!["/bin/cat".into()]], Default::default()).unwrap(),
    );
    let wake = Arc::new(tokio::sync::Notify::new());
    let connect = |key| {
        let mut config = DriverConfig::new(DriverTarget::Local {
            host: host.clone(),
            access: crate::Access::ALL,
            key: SecretKey::from_bytes(&[key; 32]),
        });
        config.claim_writer = true;
        let notification = wake.clone();
        Driver::spawn_on(
            config,
            Arc::new(move || notification.notify_one()),
            &tokio::runtime::Handle::current(),
        )
    };
    let mut writer = connect(1);
    service_until(&mut writer, &wake, Driver::is_writer).await;
    let mut observer = connect(2);
    service_until(&mut observer, &wake, |d| d.status().error.is_some()).await;
    assert_eq!(observer.status().error, Some(DriverError::Busy));
    assert_eq!(observer.input_authority(), None);
    writer.release().unwrap();
    service_until(&mut writer, &wake, |d| {
        d.status().lease == LeaseState::Unclaimed
    })
    .await;
    observer.claim().unwrap();
    service_until(&mut observer, &wake, Driver::is_writer).await;
    assert_eq!(observer.status().error, None);
    observer.shutdown().await;
    writer.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn reacquire_rejects_old_queued_input_and_reconnect_stays_read_only() {
    let host = Arc::new(
        crate::Host::from_commands(&[vec!["/bin/cat".into()]], Default::default()).unwrap(),
    );
    let mut config = DriverConfig::new(DriverTarget::Local {
        host,
        access: crate::Access::ALL,
        key: SecretKey::from_bytes(&[8; 32]),
    });
    config.claim_writer = true;
    let wake = Arc::new(tokio::sync::Notify::new());
    let notification = wake.clone();
    let mut driver = Driver::spawn_on(
        config,
        Arc::new(move || notification.notify_one()),
        &tokio::runtime::Handle::current(),
    );
    // The worker cannot claim before the UI accepts the first checkpoint.
    tokio::time::timeout(Duration::from_secs(3), wake.notified())
        .await
        .unwrap();
    assert_eq!(driver.status().lease, LeaseState::Unclaimed);
    service_until(&mut driver, &wake, Driver::is_writer).await;
    let old_authority = driver.input_authority().unwrap();
    driver.release().unwrap();
    driver.claim().unwrap();
    let stale = driver
        .input(DriverInput::Bytes(b"must not reach the PTY".to_vec()))
        .unwrap();
    service_until(&mut driver, &wake, |driver| {
        driver.status().error == Some(DriverError::AuthorityChanged)
    })
    .await;
    assert_ne!(driver.input_authority(), Some(old_authority));
    assert!(
        !driver
            .status()
            .pending
            .iter()
            .any(|input| input.id == stale)
    );
    driver.reconnect().unwrap();
    service_until(&mut driver, &wake, |driver| {
        let status = driver.status();
        status.connection == ConnectionState::Connected
            && status.lease == LeaseState::Unclaimed
            && status.error.is_none()
    })
    .await;
    assert_eq!(driver.input_authority(), None);
    assert_eq!(
        driver.input(DriverInput::Bytes(b"read-only".to_vec())),
        Err(DriverError::ReadOnly)
    );
    driver.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn rejected_bracketed_pastes_do_not_exhaust_pending_evidence() {
    let host = Arc::new(
        crate::Host::from_commands(
            &[vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '\\033[?2004h\\033]2;paste-ready\\007'; exec cat".into(),
            ]],
            Default::default(),
        )
        .unwrap(),
    );
    let mut config = DriverConfig::new(DriverTarget::Local {
        host,
        access: crate::Access::ALL,
        key: SecretKey::generate(),
    });
    config.claim_writer = true;
    let wake = Arc::new(tokio::sync::Notify::new());
    let notification = wake.clone();
    let mut driver = Driver::spawn_on(
        config,
        Arc::new(move || notification.notify_one()),
        &tokio::runtime::Handle::current(),
    );
    service_until(&mut driver, &wake, |driver| {
        driver.is_writer() && driver.replica().session().unwrap().info().title == "paste-ready"
    })
    .await;
    for _ in 0..=COMMAND_CAPACITY {
        let id = driver
            .input(DriverInput::Paste {
                bytes: vec![b'x'; crate::MAX_INPUT],
                bracketed: true,
            })
            .unwrap();
        service_until(&mut driver, &wake, |driver| driver.status().error.is_some()).await;
        assert!(!driver.status().pending.iter().any(|input| input.id == id));
        driver.claim().unwrap();
        service_until(&mut driver, &wake, Driver::is_writer).await;
    }
    let id = driver
        .input(DriverInput::Bytes(b"accepted".to_vec()))
        .unwrap();
    service_until(&mut driver, &wake, |driver| {
        driver.status().last_receipt.is_some_and(|(input, status)| {
            input == id && matches!(status, InputStatus::Accepted { .. })
        })
    })
    .await;
    assert!(driver.status().pending.is_empty());
    driver.shutdown().await;
}
