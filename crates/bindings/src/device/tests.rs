use super::*;
use crate::remote_input_id;
use std::{sync::mpsc, thread, time::Instant};
use terminal_engine_remote::{
    Access,
    device::{Config, Control, Device, Grant, Identity, control, registry},
};

fn identity(write: bool) -> Identity {
    Identity {
        name: "bindings-contract".into(),
        grant: Grant {
            access: Access {
                write,
                ..Access::READ_ONLY
            },
            session: None,
            expires: None,
        },
    }
}

fn endpoint(device: &Device) -> DeviceEndpoint {
    DeviceEndpoint {
        endpoint_id: device.local_addr().id.to_string(),
        address: device.local_addr().ip_addrs().next().unwrap().to_string(),
    }
}

fn wait_for_text(client: &DeviceClient, session: &DeviceSession, text: &str) -> RemoteObservation {
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut observation = client.sync(session.clone()).unwrap();
    while !observation.observation.text.contains(text) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "missing {text:?}");
        observation = client
            .watch(
                session.clone(),
                remaining.as_millis().min(u128::from(u32::MAX)) as u32,
            )
            .unwrap();
    }
    observation
}

#[test]
fn approved_app_controls_real_device_sessions_without_owner_credentials() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let root = tempfile::tempdir().unwrap();
        let host_dir = root.path().join("host");
        let app_dir = root.path().join("app-device");
        registry::initialize(&host_dir).unwrap();
        registry::initialize(&app_dir).unwrap();
        let host = Device::start(
            &host_dir,
            Config {
                commands: vec![vec!["/bin/cat".into()], vec!["/bin/cat".into()]],
                #[cfg(feature = "directory")]
                directory: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let device = Device::start(
            &app_dir,
            Config {
                #[cfg(feature = "directory")]
                directory: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let ticket = control(
            &host_dir,
            Control::Invite {
                name: "bindings-device".into(),
                grant: identity(true).grant,
                ttl: 90,
                automatic: true,
            },
        )
        .await
        .unwrap();
        control(
            &app_dir,
            Control::Redeem {
                ticket: ticket.as_str().unwrap().into(),
                name: "bindings-host".into(),
            },
        )
        .await
        .unwrap();

        let key = DeviceAppKey::generate();
        let client = DeviceClient::connect(endpoint(&device), key.clone()).unwrap();
        assert_eq!(client.id(), key.id());
        assert!(
            client.hosts().is_err(),
            "unapproved app must not list hosts"
        );
        control(
            &app_dir,
            Control::SetApp {
                id: client.id().parse().unwrap(),
                identity: identity(true),
            },
        )
        .await
        .unwrap();
        let hosts = client.hosts().unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].host_id, host.id().to_string());
        assert_eq!(hosts[0].name, "bindings-host");
        let sessions = client.sessions(hosts[0].host_id.clone()).unwrap();
        assert_eq!(sessions.len(), 2);
        let first = &sessions[0];
        let second = &sessions[1];
        let initial = client.watch(first.clone(), 4_000).unwrap();
        assert_eq!(initial.cursor.session_id, first.session_id);
        let watcher = idle_watch(&client, first, None);
        let concurrent = client.clone();
        let watched = first.clone();
        let (done, result) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || done.send(concurrent.sync(watched)).unwrap());
        let synchronized = result.recv_timeout(Duration::from_secs(2));
        if synchronized.is_err() {
            client.shutdown().unwrap();
        }
        assert_eq!(
            synchronized.unwrap().unwrap().cursor.session_id,
            first.session_id
        );
        reader.join().unwrap();
        assert!(
            !watcher.is_finished(),
            "sync must finish without waking the idle watch"
        );
        client.claim(first.clone()).unwrap();
        client
            .input(
                first.clone(),
                remote_input_id(),
                b"raw-concurrent\n".to_vec(),
            )
            .unwrap();
        assert!(watcher.join().unwrap().is_ok());
        client.release(first.clone()).unwrap();
        #[cfg(feature = "directory")]
        {
            let entry = client.directory(host.id().to_string()).unwrap();
            assert_eq!(entry.host_id, host.id().to_string());
            let mut listed: Vec<_> = entry.sessions.into_iter().map(|s| s.session_id).collect();
            let mut expected: Vec<_> = sessions.iter().map(|s| s.session_id.clone()).collect();
            listed.sort_unstable();
            expected.sort_unstable();
            assert_eq!(listed, expected);
            assert!(entry.expires > terminal_engine_remote::device::now());
        }
        // Replica state must not leak across two attachments on one app connection.
        assert_eq!(
            client.sync(second.clone()).unwrap().cursor.session_id,
            second.session_id
        );
        assert_eq!(
            client.sync(first.clone()).unwrap().cursor.session_id,
            first.session_id
        );
        assert!(
            client
                .input(first.clone(), remote_input_id(), b"no-lease\n".to_vec())
                .is_err()
        );
        client.claim(first.clone()).unwrap();
        let id = remote_input_id();
        let sent = client
            .input(first.clone(), id.clone(), b"typed-device\n".to_vec())
            .unwrap();
        match sent {
            RemoteInputStatus::Accepted { receipt, .. } => {
                assert_eq!(receipt.session_id(), first.session_id);
                assert_eq!(receipt.end() - receipt.start(), 13);
            }
            RemoteInputStatus::Unknown => panic!("input must be admitted"),
        }
        let observed = wait_for_text(&client, first, "typed-device");
        assert!(observed.cursor.sequence >= initial.cursor.sequence);
        assert!(
            !client
                .sync(second.clone())
                .unwrap()
                .observation
                .text
                .contains("typed-device")
        );
        assert!(matches!(
            client.receipt(first.clone(), id).unwrap(),
            RemoteInputStatus::Accepted { .. }
        ));
        client.resize(first.clone(), 93, 31).unwrap();
        let resized = client.sync(first.clone()).unwrap();
        assert_eq!(
            (resized.observation.columns, resized.observation.rows),
            (93, 31)
        );
        client.release(first.clone()).unwrap();
        assert!(
            client
                .input(first.clone(), remote_input_id(), b"released\n".to_vec())
                .is_err()
        );

        let target = client.target(second.clone()).unwrap();
        let same_target = client.target(second.clone()).unwrap();
        let initial_target = target.sync().unwrap();
        target.claim().unwrap();
        let watcher = idle_watch(&client, second, Some(target.clone()));
        let concurrent = target.clone();
        let (done, result) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || done.send(concurrent.sync()).unwrap());
        let synchronized = result.recv_timeout(Duration::from_secs(2));
        if synchronized.is_err() {
            client.shutdown().unwrap();
        }
        assert_eq!(
            synchronized.unwrap().unwrap().cursor.sequence,
            initial_target.cursor.sequence
        );
        reader.join().unwrap();
        assert!(
            !watcher.is_finished(),
            "target sync must not wake the idle watch"
        );
        assert!(matches!(
            same_target.lease().unwrap(),
            DeviceLeaseState::Held
        ));
        target
            .input(remote_input_id(), b"target-concurrent\n".to_vec())
            .unwrap();
        let mut observed = watcher.join().unwrap().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while observed
            .observation
            .text
            .matches("target-concurrent")
            .count()
            < 2
        {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "missing echo and child output");
            observed = target.watch(remaining.as_millis().max(1) as u32).unwrap();
        }
        assert!(matches!(target.watch(1), Err(RemoteError::TimedOut)));
        assert!(matches!(
            same_target.lease().unwrap(),
            DeviceLeaseState::Uncertain
        ));
        assert!(
            target
                .input(remote_input_id(), b"uncertain\n".to_vec())
                .is_err()
        );
        target.claim().unwrap();
        assert!(matches!(
            same_target.lease().unwrap(),
            DeviceLeaseState::Held
        ));
        let watcher = idle_watch(&client, second, Some(target.clone()));
        target.release().unwrap();
        target.shutdown().unwrap();
        assert!(matches!(watcher.join().unwrap(), Err(RemoteError::Closed)));
        assert!(matches!(same_target.sync(), Err(RemoteError::Closed)));
        let fresh = client.target(second.clone()).unwrap();
        assert!(matches!(
            fresh.lease().unwrap(),
            DeviceLeaseState::Unclaimed
        ));
        fresh.claim().unwrap();
        target.shutdown().unwrap();
        assert!(matches!(fresh.lease().unwrap(), DeviceLeaseState::Held));
        fresh.shutdown().unwrap();

        // A second app has no writer authority, even on the same local broker.
        let observer = DeviceClient::connect(endpoint(&device), DeviceAppKey::generate()).unwrap();
        let mut observer_identity = identity(false);
        observer_identity.grant.session = Some(first.clone().native().unwrap().1);
        control(
            &app_dir,
            Control::SetApp {
                id: observer.id().parse().unwrap(),
                identity: observer_identity.clone(),
            },
        )
        .await
        .unwrap();
        assert!(observer.claim(first.clone()).is_err());
        assert!(observer.sync(second.clone()).is_err());
        assert_eq!(
            observer.sessions(first.host_id.clone()).unwrap()[0].session_id,
            first.session_id
        );
        #[cfg(feature = "directory")]
        assert_eq!(
            observer
                .directory(first.host_id.clone())
                .unwrap()
                .sessions
                .into_iter()
                .map(|s| s.session_id)
                .collect::<Vec<_>>(),
            vec![first.session_id.clone()],
        );
        assert!(
            observer
                .sync(first.clone())
                .unwrap()
                .observation
                .text
                .contains("typed-device")
        );
        // Keep the same app connection and replica through both grant changes.
        let observer_id = observer.id().parse().unwrap();
        let cursor = |observation: RemoteObservation| terminal_engine_remote::Cursor {
            session: observer_identity.grant.session.unwrap(),
            sequence: observation.cursor.sequence,
        };
        assert!(cursor(observer.sync(first.clone()).unwrap()).is_projected());
        let mut upgraded = observer_identity.clone();
        upgraded.grant.access.history = true;
        control(
            &app_dir,
            Control::SetApp {
                id: observer_id,
                identity: upgraded,
            },
        )
        .await
        .unwrap();
        assert!(!cursor(observer.sync(first.clone()).unwrap()).is_projected());
        client.claim(first.clone()).unwrap();
        client
            .input(
                first.clone(),
                remote_input_id(),
                b"after-upgrade\n".to_vec(),
            )
            .unwrap();
        client.release(first.clone()).unwrap();
        wait_for_text(&observer, first, "after-upgrade");
        control(
            &app_dir,
            Control::SetApp {
                id: observer_id,
                identity: observer_identity.clone(),
            },
        )
        .await
        .unwrap();
        assert!(cursor(observer.sync(first.clone()).unwrap()).is_projected());
        control(
            &app_dir,
            Control::RevokeApp {
                id: observer.id().parse().unwrap(),
            },
        )
        .await
        .unwrap();
        assert!(observer.sessions(first.host_id.clone()).is_err());
        observer.shutdown().unwrap();

        // Closing releases a concurrent watch caller and is idempotent.
        // The raw replica must include both echoes before an idle shutdown watch.
        let mut drained = client.sync(second.clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while drained
            .observation
            .text
            .matches("target-concurrent")
            .count()
            < 2
        {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "missing complete target output");
            drained = client
                .watch(second.clone(), remaining.as_millis().max(1) as u32)
                .unwrap();
        }
        let watcher = idle_watch(&client, second, None);
        client.shutdown().unwrap();
        assert!(matches!(watcher.join().unwrap(), Err(RemoteError::Closed)));
        assert!(matches!(
            client.sync(first.clone()),
            Err(RemoteError::Closed)
        ));
        client.shutdown().unwrap();
        device.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
    });
}

fn idle_watch(
    client: &Arc<DeviceClient>,
    session: &DeviceSession,
    target: Option<Arc<DeviceTarget>>,
) -> thread::JoinHandle<Result<RemoteObservation>> {
    let (host, id) = session.clone().native().unwrap();
    let (started, waiting) = mpsc::sync_channel(1);
    let is_target = target.is_some();
    client
        .owner
        .run(move |state| async move {
            if is_target {
                state
                    .targets
                    .borrow()
                    .get(&(host, id))
                    .unwrap()
                    .on_wait(started);
            } else {
                *state.replica(host, id).waiting.borrow_mut() = Some(started);
            }
            Ok(())
        })
        .unwrap();
    let client = client.clone();
    let session = session.clone();
    let watcher = thread::spawn(move || match target {
        Some(target) => target.watch(10_000),
        None => client.watch(session, 10_000),
    });
    waiting.recv_timeout(Duration::from_secs(2)).unwrap();
    watcher
}

#[test]
fn app_key_round_trip_and_nonlocal_endpoint_rejection() {
    let key = DeviceAppKey::generate();
    let restored = DeviceAppKey::from_bytes(key.to_bytes()).unwrap();
    assert_eq!(restored.id(), key.id());
    assert!(matches!(
        DeviceAppKey::from_bytes(vec![0; 31]),
        Err(RemoteError::Invalid { .. })
    ));
    let endpoint = DeviceEndpoint {
        endpoint_id: SecretKey::generate().public().to_string(),
        address: "192.0.2.1:1234".into(),
    };
    assert!(matches!(
        DeviceClient::connect(endpoint, key),
        Err(RemoteError::Invalid { .. })
    ));
}
