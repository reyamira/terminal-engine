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

        // A second app has no writer authority, even on the same local broker.
        let observer = DeviceClient::connect(endpoint(&device), DeviceAppKey::generate()).unwrap();
        let mut observer_identity = identity(false);
        observer_identity.grant.session = Some(first.clone().native().unwrap().1);
        control(
            &app_dir,
            Control::SetApp {
                id: observer.id().parse().unwrap(),
                identity: observer_identity,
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
        control(
            &app_dir,
            Control::RevokeApp {
                id: observer.id().parse().unwrap(),
            },
        )
        .await
        .unwrap();
        assert!(observer.sessions(first.host_id.clone()).is_err());
        observer.close().unwrap();

        // Closing releases a concurrent watch caller and is idempotent.
        let watching = client.clone();
        let watched = second.clone();
        let (started, waiting) = mpsc::sync_channel(1);
        let watcher = thread::spawn(move || {
            started.send(()).unwrap();
            loop {
                match watching.watch(watched.clone(), 10_000) {
                    Ok(_) => continue,
                    Err(RemoteError::Closed) => break,
                    Err(error) => panic!("unexpected watch failure: {error}"),
                }
            }
        });
        waiting.recv().unwrap();
        client.close().unwrap();
        watcher.join().unwrap();
        assert!(matches!(
            client.sync(first.clone()),
            Err(RemoteError::Closed)
        ));
        client.close().unwrap();
        device.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
    });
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
