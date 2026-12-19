#![cfg(feature = "device")]

use std::{
    os::unix::fs::{PermissionsExt, symlink},
    time::Duration,
};
use terminal_engine_remote::{
    Access, Client, EndpointAddr, Error, Host, InputStatus, Network, Replica, Request, Response,
    SecretKey, Uuid,
    device::{Config, Control, Device, DeviceClient, Grant, Identity, registry},
    read_key,
    supervisor::{self, Lifetime, Supervisor, SupervisorClient},
};

struct OwnerProcess(std::process::Child);
impl Drop for OwnerProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_process(command: &mut std::process::Command) -> (OwnerProcess, String) {
    use std::{io::BufRead, process::Stdio};

    let mut process = OwnerProcess(
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let stdout = process.0.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut ready = String::new();
        let result = std::io::BufReader::new(stdout).read_line(&mut ready);
        let _ = send.send(result.map(|_| ready));
    });
    let ready = receive
        .recv_timeout(Duration::from_secs(5))
        .expect("service did not report startup")
        .unwrap();
    reader.join().unwrap();
    (process, ready)
}

fn grant() -> Identity {
    Identity {
        name: "supervisor-test".into(),
        grant: Grant {
            access: Access::ALL,
            session: None,
            expires: None,
        },
    }
}

async fn owner(device: &Device, directory: &std::path::Path) -> DeviceClient {
    DeviceClient::new(
        device.local_addr().clone(),
        read_key(&directory.join("owner.key")).unwrap(),
    )
    .await
    .unwrap()
}

async fn address(owner: &DeviceClient) -> EndpointAddr {
    serde_json::from_value(owner.call(Control::Status).await.unwrap()["address"].clone()).unwrap()
}

#[tokio::test]
async fn app_disconnect_and_device_restart_preserve_sessions_but_not_writer_leases() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let root = tempfile::tempdir().unwrap();
        let device_dir = root.path().join("device");
        let supervisor_dir = root.path().join("supervisor");
        registry::initialize(&device_dir).unwrap();
        let node = Device::start(&device_dir, Config::default()).await.unwrap();
        let identity = supervisor::initialize(&supervisor_dir, node.id()).unwrap();
        let owner_client = owner(&node, &device_dir).await;
        owner_client
            .call(Control::SetPublisher {
                id: identity.publisher,
                identity: grant(),
            })
            .await
            .unwrap();
        let writer_key = SecretKey::generate();
        owner_client
            .call(Control::SetDevice {
                id: writer_key.public(),
                identity: grant(),
            })
            .await
            .unwrap();
        let host = Host::from_commands(&[vec!["/bin/cat".into()]], Default::default()).unwrap();
        let local_key = SecretKey::generate();
        let local_grant = Grant {
            access: Access {
                write: true,
                history: true,
                files: false,
            },
            session: None,
            expires: None,
        };
        let apps = std::collections::HashMap::from([(local_key.public(), local_grant)]);
        let limits = supervisor::Limits {
            control_connections: 4,
            pending_requests: 2,
            local_apps: 1,
            ..Default::default()
        };
        let mut service =
            Supervisor::prepare_with_limits(&supervisor_dir, Lifetime::UntilStopped, apps, limits)
                .unwrap()
                .start(host)
                .await
                .unwrap();
        assert_eq!(service.limits(), limits);
        let local = Client::connect(
            Network::direct(local_key),
            service.discovery().local.clone().unwrap(),
        )
        .await
        .unwrap();
        let controller = SupervisorClient::open(&supervisor_dir).await.unwrap();
        let initial = controller.status().await.unwrap();
        assert_eq!(initial.limits, limits);
        let session = initial.sessions[0];
        assert!(initial.published.is_empty());

        // Knowing the endpoint or controller public ID never grants control.
        let stranger =
            SupervisorClient::connect(service.discovery().clone(), SecretKey::generate())
                .await
                .unwrap();
        assert!(stranger.stop().await.is_err());
        stranger.close().await;
        let mut stale = service.discovery().clone();
        stale.instance = Uuid::new_v4();
        let stale = SupervisorClient::connect(
            stale,
            read_key(&supervisor_dir.join("controller.key")).unwrap(),
        )
        .await
        .unwrap();
        assert!(matches!(stale.stop().await, Err(Error::Denied)));
        stale.close().await;

        controller
            .republish(node.local_addr().clone(), vec![session])
            .await
            .unwrap();
        // Reject duplicate selections without withdrawing the live publication.
        assert!(
            controller
                .republish(node.local_addr().clone(), vec![session, session])
                .await
                .is_err()
        );
        assert_eq!(controller.status().await.unwrap().published, [session]);
        controller.close().await;

        // A valid publisher grant on the wrong device is not a device identity.
        let other_dir = root.path().join("other-device");
        registry::initialize(&other_dir).unwrap();
        let other = Device::start(&other_dir, Config::default()).await.unwrap();
        let other_owner = owner(&other, &other_dir).await;
        other_owner
            .call(Control::SetPublisher {
                id: identity.publisher,
                identity: grant(),
            })
            .await
            .unwrap();
        let controller = SupervisorClient::open(&supervisor_dir).await.unwrap();
        assert!(matches!(
            controller
                .republish(other.local_addr().clone(), vec![session])
                .await,
            Err(Error::Denied)
        ));
        assert_eq!(controller.status().await.unwrap().published, [session]);
        controller.close().await;
        other_owner.close().await;
        other.shutdown().await.unwrap();

        let writer = Client::connect(
            Network::direct(writer_key.clone()),
            address(&owner_client).await,
        )
        .await
        .unwrap();
        writer.call(Request::Attach { session }).await.unwrap();
        writer.call(Request::Claim).await.unwrap();
        local.call(Request::Attach { session }).await.unwrap();
        assert!(matches!(
            local.call(Request::Claim).await,
            Err(Error::WriterOwned)
        ));
        writer.call(Request::Release).await.unwrap();
        local.call(Request::Claim).await.unwrap();
        assert!(matches!(
            local.focus(Uuid::new_v4(), true).await.unwrap(),
            InputStatus::Accepted { .. }
        ));
        local.call(Request::Release).await.unwrap();
        writer.call(Request::Claim).await.unwrap();
        writer
            .call(Request::Resize {
                columns: 91,
                rows: 27,
            })
            .await
            .unwrap();
        let input = Uuid::new_v4();
        assert!(matches!(
            writer
                .call(Request::Input {
                    id: input,
                    bytes: b"survives\n".to_vec()
                })
                .await
                .unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));
        writer.close().await;
        let controller = SupervisorClient::open(&supervisor_dir).await.unwrap();
        assert_eq!(controller.status().await.unwrap().sessions, [session]);

        owner_client.close().await;
        node.shutdown().await.unwrap();
        // Device absence does not replace or terminate the independent PTY.
        let mut offline = Replica::new();
        offline.sync(&local).await.unwrap();
        assert_eq!(offline.session().unwrap().info().columns, 91);
        assert_eq!(controller.status().await.unwrap().sessions, [session]);
        let node = Device::start(&device_dir, Config::default()).await.unwrap();
        assert_eq!(node.id(), identity.device);
        let owner_client = owner(&node, &device_dir).await;
        // A new daemon does not receive sessions before an explicit reattach.
        let before = owner_client.call(Control::Status).await.unwrap();
        assert_eq!(before["publications"], serde_json::json!({}));
        controller
            .republish(node.local_addr().clone(), vec![session])
            .await
            .unwrap();
        let writer = Client::connect(
            Network::direct(writer_key.clone()),
            address(&owner_client).await,
        )
        .await
        .unwrap();
        writer.call(Request::Attach { session }).await.unwrap();
        writer.call(Request::Claim).await.unwrap();
        let mut replica = Replica::new();
        replica.sync(&writer).await.unwrap();
        assert_eq!(replica.session().unwrap().info().columns, 91);
        assert_eq!(replica.session().unwrap().info().rows, 27);
        assert!(matches!(
            writer.call(Request::Receipt { id: input }).await.unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));

        controller.withdraw().await.unwrap();
        writer.close().await;
        controller
            .republish(node.local_addr().clone(), vec![session])
            .await
            .unwrap();
        // Withdrawal ends the old route. Reconnect explicitly; never replay a
        // previous writer claim onto the new publication.
        let writer = Client::connect(Network::direct(writer_key), address(&owner_client).await)
            .await
            .unwrap();
        writer.call(Request::Attach { session }).await.unwrap();
        writer.call(Request::Claim).await.unwrap();
        controller.stop().await.unwrap();
        service.stopped().await.unwrap();
        assert!(!supervisor_dir.join("supervisor.json").exists());
        writer.close().await;
        controller.close().await;
        local.close().await;
        owner_client.close().await;
        node.shutdown().await.unwrap();
    })
    .await
    .expect("supervisor lifecycle deadline");
}

#[test]
fn replacement_control_files_must_remain_private_and_unlinked() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = SecretKey::generate();
    let address = EndpointAddr::from(key.public())
        .with_ip_addr("127.0.0.1:4433".parse::<std::net::SocketAddr>().unwrap());
    let file = root.path().join("control.json");
    std::fs::write(&file, serde_json::to_vec(&address).unwrap()).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        supervisor::read_device_address(&file).unwrap().id,
        key.public()
    );
    let link = root.path().join("linked.json");
    symlink(&file, &link).unwrap();
    assert!(supervisor::read_device_address(&link).is_err());
    std::fs::hard_link(&file, &link.with_extension("hard")).unwrap();
    assert!(supervisor::read_device_address(&file).is_err());
    std::fs::remove_file(link.with_extension("hard")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(supervisor::read_device_address(&file).is_err());
}

#[tokio::test]
async fn explicit_lifetime_stops_ownership_without_any_clients() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("supervisor");
        supervisor::initialize(&directory, SecretKey::generate().public()).unwrap();
        let host = Host::from_commands(&[vec!["/bin/cat".into()]], Default::default()).unwrap();
        let mut service = Supervisor::start(&directory, host, Lifetime::StopAfter { seconds: 1 })
            .await
            .unwrap();
        service.stopped().await.unwrap();
        assert!(!directory.join("supervisor.json").exists());
    })
    .await
    .expect("lifetime shutdown deadline");
}

#[tokio::test]
async fn startup_reservation_locks_before_launch_and_rejects_embedded_mailboxes() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("supervisor");
    supervisor::initialize(&directory, SecretKey::generate().public()).unwrap();
    let prepared =
        Supervisor::prepare(&directory, Lifetime::UntilStopped, Default::default()).unwrap();
    assert!(matches!(
        Supervisor::prepare(&directory, Lifetime::UntilStopped, Default::default()),
        Err(Error::Busy)
    ));
    drop(prepared);
    let prepared =
        Supervisor::prepare(&directory, Lifetime::UntilStopped, Default::default()).unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    let observed = wakes.clone();
    let (host, _owner) = Host::embedded_with_waker(Arc::new(move || {
        observed.fetch_add(1, Ordering::Relaxed);
    }));
    let result = tokio::time::timeout(Duration::from_secs(1), prepared.start(host))
        .await
        .expect("embedded rejection must not wait for its owner");
    assert!(matches!(result, Err(Error::Invalid(_))));
    assert_eq!(wakes.load(Ordering::Relaxed), 0);
    assert!(!directory.join("supervisor.json").exists());
    Supervisor::prepare(&directory, Lifetime::UntilStopped, Default::default()).unwrap();
}

#[test]
fn owner_limits_validate_before_reserving_credentials() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("supervisor");
    supervisor::initialize(&directory, SecretKey::generate().public()).unwrap();
    let invalid = supervisor::Limits {
        pending_requests: 0,
        ..Default::default()
    };
    assert!(matches!(
        Supervisor::prepare_with_limits(
            &directory,
            Lifetime::UntilStopped,
            Default::default(),
            invalid,
        ),
        Err(Error::Invalid(_))
    ));
    let limits = supervisor::Limits {
        control_connections: 128,
        pending_requests: 128,
        local_apps: 256,
        ..Default::default()
    };
    let reservation = Supervisor::prepare_with_limits(
        &directory,
        Lifetime::UntilStopped,
        Default::default(),
        limits,
    )
    .unwrap();
    drop(reservation);
    let apps = std::collections::HashMap::from([
        (
            SecretKey::generate().public(),
            Grant {
                access: Access::READ_ONLY,
                session: None,
                expires: None,
            },
        ),
        (
            SecretKey::generate().public(),
            Grant {
                access: Access::READ_ONLY,
                session: None,
                expires: None,
            },
        ),
    ]);
    assert!(matches!(
        Supervisor::prepare_with_limits(
            &directory,
            Lifetime::UntilStopped,
            apps,
            supervisor::Limits {
                local_apps: 1,
                ..limits
            },
        ),
        Err(Error::Invalid(_))
    ));
    let overflow = supervisor::Limits {
        control_connections: usize::MAX,
        ..Default::default()
    };
    assert!(matches!(
        Supervisor::prepare_with_limits(
            &directory,
            Lifetime::UntilStopped,
            Default::default(),
            overflow,
        ),
        Err(Error::Invalid(_))
    ));
}

fn marker_config(marker: &std::path::Path) -> serde_json::Value {
    serde_json::json!({
        "commands": [["/bin/sh", "-c", "printf started > \"$1\"", "supervisor-test", marker]],
        "lifetime": {"policy": "until_stopped"}
    })
}

#[test]
fn cli_rejects_invalid_startup_before_running_commands() {
    use std::process::Command;

    let binary = env!("CARGO_BIN_EXE_terminal-engine-supervisor");
    for case in [
        "lifetime",
        "local_files",
        "local_identity",
        "local_expiry",
        "identity",
        "permissions",
    ] {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("supervisor");
        let identity = supervisor::initialize(&directory, SecretKey::generate().public()).unwrap();
        let marker = root.path().join("command-ran");
        let mut config = marker_config(&marker);
        match case {
            "lifetime" => {
                config["lifetime"] = serde_json::json!({"policy": "stop_after", "seconds": 0})
            }
            "local_files" | "local_identity" | "local_expiry" => {
                let id = if case == "local_identity" {
                    identity.publisher
                } else {
                    SecretKey::generate().public()
                };
                config["local_apps"] = serde_json::json!({
                    id.to_string(): {
                        "access": {"write": true, "history": false, "files": case == "local_files"},
                        "expires": if case == "local_expiry" { Some(1_u64) } else { None }
                    }
                });
            }
            "identity" => {
                let mut invalid = identity;
                invalid.service = SecretKey::generate().public();
                std::fs::write(
                    directory.join("identity.json"),
                    serde_json::to_vec(&invalid).unwrap(),
                )
                .unwrap();
            }
            "permissions" => {
                std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let config_path = root.path().join("launch.json");
        std::fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();
        let rejected = Command::new(binary)
            .arg("serve")
            .arg(&directory)
            .arg(config_path)
            .output()
            .unwrap();
        assert!(!rejected.status.success(), "{case}");
        assert!(!marker.exists(), "{case} ran a command");
        assert!(!directory.join("supervisor.json").exists(), "{case}");
    }
}

#[test]
fn cli_serves_inspects_and_stops_a_separate_owner_process() {
    use std::io::BufRead;
    use std::process::{Command, Stdio};

    let binary = env!("CARGO_BIN_EXE_terminal-engine-supervisor");
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("supervisor");
    let device = SecretKey::generate().public().to_string();
    let initialized = Command::new(binary)
        .arg("init")
        .arg(&directory)
        .arg(device)
        .output()
        .unwrap();
    assert!(
        initialized.status.success(),
        "{}",
        String::from_utf8_lossy(&initialized.stderr)
    );
    let config = root.path().join("launch.json");
    std::fs::write(
        &config,
        br#"{"commands":[["/bin/cat"]],"lifetime":{"policy":"stop_after","seconds":5}}"#,
    )
    .unwrap();
    let mut owner = OwnerProcess(
        Command::new(binary)
            .arg("serve")
            .arg(&directory)
            .arg(config)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut started = String::new();
    std::io::BufReader::new(owner.0.stdout.take().unwrap())
        .read_line(&mut started)
        .unwrap();
    let discovery: supervisor::Discovery = serde_json::from_str(&started).unwrap();
    let marker = root.path().join("duplicate-command-ran");
    let duplicate_config = root.path().join("duplicate.json");
    let duplicate = marker_config(&marker);
    #[cfg(feature = "delivery-store")]
    let duplicate = {
        let mut config = duplicate;
        config["delivery_store"] = serde_json::json!(root.path().join("duplicate-delivery"));
        config
    };
    std::fs::write(&duplicate_config, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    let rejected = Command::new(binary)
        .arg("serve")
        .arg(&directory)
        .arg(duplicate_config)
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(!marker.exists(), "duplicate startup ran a command");
    #[cfg(feature = "delivery-store")]
    assert!(!root.path().join("duplicate-delivery").exists());
    let inspected = Command::new(binary)
        .arg("inspect")
        .arg(&directory)
        .output()
        .unwrap();
    assert!(
        inspected.status.success(),
        "{}",
        String::from_utf8_lossy(&inspected.stderr)
    );
    let status: supervisor::Status = serde_json::from_slice(&inspected.stdout).unwrap();
    assert_eq!(status.instance, discovery.instance);
    assert_eq!(status.sessions.len(), 1);
    let stopped = Command::new(binary)
        .arg("stop")
        .arg(&directory)
        .output()
        .unwrap();
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert!(owner.0.wait().unwrap().success());
    assert!(!directory.join("supervisor.json").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn interrupted_initialization_never_exposes_partial_credentials() {
    use std::{os::unix::process::ExitStatusExt, process::Command};

    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("supervisor");
    let device = SecretKey::generate().public();
    let status = Command::new("/bin/sh")
        .args([
            "-c",
            "ulimit -c 0; ulimit -f 0; exec \"$@\"",
            "supervisor-crash",
        ])
        .arg(env!("CARGO_BIN_EXE_terminal-engine-supervisor"))
        .arg("init")
        .arg(&directory)
        .arg(device.to_string())
        .status()
        .unwrap();
    assert!(status.signal().is_some(), "{status}");
    assert!(!directory.exists(), "partial credentials were published");
    let identity = supervisor::initialize(&directory, device).unwrap();
    assert_eq!(identity.device, device);
    assert_eq!(
        read_key(&directory.join("controller.key"))
            .unwrap()
            .public(),
        identity.controller
    );
    assert!(supervisor::initialize(&directory, device).is_err());
    Supervisor::prepare(&directory, Lifetime::UntilStopped, Default::default()).unwrap();
}

#[tokio::test]
async fn killed_supervisor_restarts_with_a_new_instance_and_rejects_stale_control() {
    use std::process::Command;

    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("supervisor");
    supervisor::initialize(&directory, SecretKey::generate().public()).unwrap();
    let config = root.path().join("launch.json");
    std::fs::write(
        &config,
        br#"{"commands":[["/bin/true"]],"lifetime":{"policy":"stop_after","seconds":5}}"#,
    )
    .unwrap();
    let start = || {
        let (process, ready) = start_process(
            Command::new(env!("CARGO_BIN_EXE_terminal-engine-supervisor"))
                .arg("serve")
                .arg(&directory)
                .arg(&config),
        );
        let discovery: supervisor::Discovery = serde_json::from_str(&ready).unwrap();
        (process, discovery)
    };

    let (mut first, mut stale) = start();
    let controller = SupervisorClient::open(&directory).await.unwrap();
    let previous = controller.status().await.unwrap();
    controller.close().await;
    first.0.kill().unwrap();
    assert!(!first.0.wait().unwrap().success());
    assert!(directory.join("supervisor.json").exists());

    let (mut replacement, current) = start();
    assert_ne!(stale.instance, current.instance);
    // The stable service key is not enough: control must pin the current epoch.
    stale.address = current.address;
    let stale =
        SupervisorClient::connect(stale, read_key(&directory.join("controller.key")).unwrap())
            .await
            .unwrap();
    assert!(matches!(stale.stop().await, Err(Error::Denied)));
    stale.close().await;
    let controller = SupervisorClient::open(&directory).await.unwrap();
    let restarted = controller.status().await.unwrap();
    assert_ne!(restarted.sessions, previous.sessions);
    assert!(restarted.published.is_empty());
    controller.stop().await.unwrap();
    controller.close().await;
    assert!(replacement.0.wait().unwrap().success());
    assert!(!directory.join("supervisor.json").exists());
}

#[tokio::test]
async fn failed_discovery_publication_releases_the_startup_reservation() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("supervisor");
    supervisor::initialize(&directory, SecretKey::generate().public()).unwrap();
    std::fs::create_dir(directory.join("supervisor.json")).unwrap();
    let apps = std::collections::HashMap::from([(
        SecretKey::generate().public(),
        Grant {
            access: Access::READ_ONLY,
            session: None,
            expires: None,
        },
    )]);
    let host = Host::from_commands(&[vec!["/bin/true".into()]], Default::default()).unwrap();
    assert!(
        Supervisor::start_with_local_apps(&directory, host, Lifetime::UntilStopped, apps)
            .await
            .is_err()
    );
    std::fs::remove_dir(directory.join("supervisor.json")).unwrap();
    let prepared =
        Supervisor::prepare(&directory, Lifetime::UntilStopped, Default::default()).unwrap();
    let host = Host::from_commands(&[vec!["/bin/true".into()]], Default::default()).unwrap();
    prepared
        .start(host)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    assert!(!directory.join("supervisor.json").exists());
}

#[tokio::test]
async fn killed_device_preserves_supervised_ptys_and_does_not_restore_revoked_authority() {
    use std::process::Command;

    tokio::time::timeout(Duration::from_secs(15), async {
        let root = tempfile::tempdir().unwrap();
        let device_dir = root.path().join("device");
        let supervisor_dir = root.path().join("supervisor");
        registry::initialize(&device_dir).unwrap();
        let device_id = read_key(&device_dir.join("device.key")).unwrap().public();
        let start = || {
            let (process, ready) = start_process(
                Command::new(env!("CARGO_BIN_EXE_terminal-engine-device"))
                    .arg("serve")
                    .arg(&device_dir),
            );
            (
                process,
                serde_json::from_str::<EndpointAddr>(&ready).unwrap(),
            )
        };
        let (mut daemon, local) = start();
        let identity = supervisor::initialize(&supervisor_dir, device_id).unwrap();
        let owner_key = read_key(&device_dir.join("owner.key")).unwrap();
        let administrator = DeviceClient::new(local.clone(), owner_key.clone())
            .await
            .unwrap();
        administrator
            .call(Control::SetPublisher {
                id: identity.publisher,
                identity: grant(),
            })
            .await
            .unwrap();
        let writer_key = SecretKey::generate();
        administrator
            .call(Control::SetDevice {
                id: writer_key.public(),
                identity: grant(),
            })
            .await
            .unwrap();
        let host = Host::from_commands(&[vec!["/bin/cat".into()]], Default::default()).unwrap();
        let service = Supervisor::start(&supervisor_dir, host, Lifetime::UntilStopped)
            .await
            .unwrap();
        let controller = SupervisorClient::open(&supervisor_dir).await.unwrap();
        let session = controller.status().await.unwrap().sessions[0];
        controller.republish(local, vec![session]).await.unwrap();
        let writer = Client::connect(
            Network::direct(writer_key.clone()),
            address(&administrator).await,
        )
        .await
        .unwrap();
        writer.call(Request::Attach { session }).await.unwrap();
        writer.call(Request::Claim).await.unwrap();
        writer
            .call(Request::Resize {
                columns: 103,
                rows: 31,
            })
            .await
            .unwrap();
        // Persist revocation before crashing. The old live stream must lose authority.
        administrator
            .call(Control::RevokeDevice {
                id: writer_key.public(),
            })
            .await
            .unwrap();
        assert!(writer.call(Request::Claim).await.is_err());
        daemon.0.kill().unwrap();
        assert!(!daemon.0.wait().unwrap().success());
        writer.close().await;
        administrator.close().await;

        let (mut replacement, local) = start();
        let administrator = DeviceClient::new(local.clone(), owner_key).await.unwrap();
        let state = administrator.call(Control::Status).await.unwrap();
        assert_eq!(state["publications"], serde_json::json!({}));
        assert_eq!(controller.status().await.unwrap().sessions, [session]);
        controller.republish(local, vec![session]).await.unwrap();
        let remote = address(&administrator).await;
        assert!(
            Client::connect(Network::direct(writer_key.clone()), remote.clone())
                .await
                .is_err()
        );
        administrator
            .call(Control::SetDevice {
                id: writer_key.public(),
                identity: grant(),
            })
            .await
            .unwrap();
        let writer = Client::connect(Network::direct(writer_key), remote)
            .await
            .unwrap();
        writer.call(Request::Attach { session }).await.unwrap();
        writer.call(Request::Claim).await.unwrap();
        let mut replica = Replica::new();
        replica.sync(&writer).await.unwrap();
        assert_eq!(replica.session().unwrap().info().columns, 103);
        assert_eq!(replica.session().unwrap().info().rows, 31);
        writer.close().await;
        controller.close().await;
        service.shutdown().await.unwrap();
        administrator.close().await;
        // The no-command device has no PTY descendants to clean up.
        replacement.0.kill().unwrap();
        replacement.0.wait().unwrap();
    })
    .await
    .expect("isolated device crash recovery deadline");
}
