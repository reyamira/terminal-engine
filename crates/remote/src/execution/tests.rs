use super::super::{Argument, Client};
use super::*;
use crate::Network;
use std::net::Ipv4Addr;

fn operation(script: &str, directory: &std::path::Path) -> Operation {
    let mut operation = Operation::new("/bin/sh", directory);
    operation.arguments = vec![
        Argument::Literal("-c".into()),
        Argument::Literal(script.into()),
    ];
    operation.timeout = Duration::from_secs(3);
    operation
}

fn grant(names: &[&str]) -> Grant {
    Grant {
        operations: names.iter().map(|name| (*name).into()).collect(),
        environment: true,
        artifacts: true,
        expires_unix_ms: None,
    }
}

fn peer() -> EndpointId {
    crate::SecretKey::generate().public()
}

async fn started(service: &Service, id: Uuid) {
    let mut changes = service.shared.state.lock().unwrap().tasks[&id]
        .task
        .subscribe();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if changes.borrow_and_update().status != Status::Queued {
                return;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("worker start event");
}

#[tokio::test]
async fn queued_work_wakes_an_idle_worker_while_another_worker_runs() {
    use futures_util::FutureExt;
    use std::{
        future::Future,
        sync::atomic::{AtomicBool, Ordering},
        task::{Context, Wake, Waker},
    };

    struct Woken(AtomicBool);
    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let mut policy = Policy::default();
    policy.limits.workers = 2;
    policy.operations.insert(
        "hold".into(),
        operation("exec /bin/sleep 30", directory.path()),
    );
    policy.operations.insert(
        "finish".into(),
        Operation::new("/bin/true", directory.path()),
    );
    let mut server = Server::start(policy).await.unwrap();
    // Drive the two workers explicitly so their registration order is fixed.
    for worker in server.workers.drain(..) {
        worker.abort();
        let _ = worker.await;
    }
    let service = server.service();
    let owner = peer();
    service
        .set_grant(owner, grant(&["hold", "finish"]))
        .unwrap();
    let first = Command::new("hold", 1);
    service.submit(owner, first.clone()).unwrap();
    // Model a queue item whose notification was already claimed by a worker.
    assert!(service.shared.wake.notified().now_or_never().is_some());
    let mut busy = Box::pin(worker(service.shared.clone()));
    assert!(futures_util::poll!(&mut busy).is_pending());
    assert_eq!(
        service.status(owner, first.id).unwrap().status,
        Status::Running
    );

    let mut idle = Box::pin(worker(service.shared.clone()));
    let woken = Arc::new(Woken(AtomicBool::new(false)));
    let waker = Waker::from(woken.clone());
    assert!(
        idle.as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending()
    );
    let second = Command::new("finish", 2);
    service.submit(owner, second.clone()).unwrap();
    assert!(
        woken.0.load(Ordering::SeqCst),
        "idle worker lost the queue wakeup"
    );

    server.workers.push(tokio::spawn(busy));
    server.workers.push(tokio::spawn(idle));
    assert_eq!(
        service
            .wait(owner, second.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Succeeded
    );
    assert_eq!(
        service.status(owner, first.id).unwrap().status,
        Status::Running
    );
    server.shutdown().await;
}

#[tokio::test]
async fn named_policy_isolation_queue_cancellation_and_replay() {
    let directory = tempfile::tempdir().unwrap();
    let mut policy = Policy::default();
    policy.limits.workers = 1;
    policy.limits.queue = 1;
    policy.limits.history = 1;
    policy.operations.insert(
        "hold".into(),
        operation("exec /bin/sleep 30", directory.path()),
    );
    let server = Server::start(policy).await.unwrap();
    let service = server.service();
    let owner = peer();
    let other = peer();
    let stranger = peer();
    service.set_grant(owner, grant(&["hold"])).unwrap();
    service.set_grant(other, grant(&["hold"])).unwrap();
    assert!(matches!(
        service.submit(stranger, Command::new("hold", 1)),
        Err(Error::Denied)
    ));
    assert!(matches!(
        service.submit(owner, Command::new("unknown", 1)),
        Err(Error::Denied)
    ));
    let first = Command::new("hold", 1);
    service.submit(owner, first.clone()).unwrap();
    started(&service, first.id).await;
    assert_eq!(service.submit(owner, first.clone()).unwrap().id, first.id);
    assert!(matches!(
        service.status(other, first.id),
        Err(Error::Denied)
    ));
    assert!(matches!(
        service.cancel(other, first.id),
        Err(Error::Denied)
    ));
    assert!(service.history(other, None, 10).unwrap().is_empty());
    let queued = Command::new("hold", 2);
    service.submit(owner, queued.clone()).unwrap();
    assert!(matches!(
        service.submit(owner, Command::new("hold", 3)),
        Err(Error::Busy)
    ));
    assert_eq!(
        service.cancel(owner, queued.id).unwrap().status,
        Status::Cancelled
    );
    service.cancel(owner, first.id).unwrap();
    assert_eq!(
        service
            .wait(owner, first.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Cancelled
    );
    // Completion evicted the queued result, but the sequence high-water survives.
    assert!(matches!(
        service.submit(owner, queued),
        Err(Error::Invalid(_))
    ));
    let third = Command::new("hold", 3);
    service.submit(owner, third.clone()).unwrap();
    started(&service, third.id).await;
    service.revoke(owner);
    assert!(matches!(
        service.result(owner, third.id),
        Err(Error::Denied)
    ));
    service.set_grant(owner, grant(&["hold"])).unwrap();
    assert_eq!(
        service
            .wait(owner, third.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Cancelled
    );
    assert_eq!(service.last_sequence(owner).unwrap(), 3);
    server.shutdown().await;
}

#[tokio::test]
async fn deadlines_cover_queue_and_running_tasks() {
    let directory = tempfile::tempdir().unwrap();
    let mut policy = Policy::default();
    policy.limits.workers = 1;
    policy.operations.insert(
        "hold".into(),
        operation("exec /bin/sleep 30", directory.path()),
    );
    let server = Server::start(policy).await.unwrap();
    let service = server.service();
    let owner = peer();
    service.set_grant(owner, grant(&["hold"])).unwrap();
    let running = Command::new("hold", 1);
    service.submit(owner, running.clone()).unwrap();
    started(&service, running.id).await;
    let mut queued = Command::new("hold", 2);
    queued.timeout_ms = Some(20);
    service.submit(owner, queued.clone()).unwrap();
    assert_eq!(
        service
            .wait(owner, queued.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::TimedOut
    );
    assert_eq!(
        service.status(owner, running.id).unwrap().status,
        Status::Running
    );
    service.cancel(owner, running.id).unwrap();
    service
        .wait(owner, running.id, Duration::from_secs(2))
        .await
        .unwrap();
    let mut deadline = Command::new("hold", 3);
    deadline.timeout_ms = Some(20);
    service.submit(owner, deadline.clone()).unwrap();
    assert_eq!(
        service
            .wait(owner, deadline.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::TimedOut
    );
    server.shutdown().await;
}

#[tokio::test]
async fn output_environment_and_artifacts_have_real_bounds() {
    let directory = tempfile::tempdir().unwrap();
    let mut policy = Policy::default();
    policy.limits.output_bytes = 8;
    let mut op = operation(
        "printf 'snapshot' > \"$TERMINAL_ENGINE_ARTIFACT_DIR/good\"; /bin/ln -s /etc/passwd \"$TERMINAL_ENGINE_ARTIFACT_DIR/outside\"; printf 'abcdefghijkl'; printf '%s' \"${HOME-unset}\" >&2; /bin/sleep 30 &",
        directory.path(),
    );
    op.artifacts.insert("good".into(), "good".into());
    op.artifacts.insert("outside".into(), "outside".into());
    policy.operations.insert("capture".into(), op);
    let server = Server::start(policy).await.unwrap();
    let service = server.service();
    let owner = peer();
    let restricted = peer();
    service.set_grant(owner, grant(&["capture"])).unwrap();
    let mut restricted_grant = grant(&["capture"]);
    restricted_grant.environment = false;
    restricted_grant.artifacts = false;
    service.set_grant(restricted, restricted_grant).unwrap();
    assert!(matches!(
        service.environment(restricted),
        Err(Error::Denied)
    ));
    let command = Command::new("capture", 1);
    service.submit(owner, command.clone()).unwrap();
    let task = service
        .wait(owner, command.id, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(task.status, Status::Succeeded);
    let result = service.result(owner, command.id).unwrap().unwrap();
    assert_eq!(result.stdout.bytes, b"abcdefgh");
    assert!(result.stdout.truncated);
    assert_eq!(result.stderr.bytes, b"unset");
    assert_eq!(result.artifacts.len(), 1);
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.starts_with("artifact outside:"))
    );
    let range = service.artifact(owner, command.id, "good", 0).unwrap();
    assert_eq!(range.bytes, b"snapshot");
    assert_eq!(
        range.artifact.digest.0,
        *blake3::hash(&range.bytes).as_bytes()
    );
    assert!(matches!(
        service.artifact(restricted, command.id, "good", 0),
        Err(Error::Denied)
    ));
    let own = Command::new("capture", 1);
    service.submit(restricted, own.clone()).unwrap();
    service
        .wait(restricted, own.id, Duration::from_secs(2))
        .await
        .unwrap();
    assert!(
        service
            .result(restricted, own.id)
            .unwrap()
            .unwrap()
            .artifacts
            .is_empty()
    );
    assert!(matches!(
        service.artifact(restricted, own.id, "good", 0),
        Err(Error::Denied)
    ));
    server.shutdown().await;
}

#[tokio::test]
async fn authenticated_network_runs_named_tasks_and_preserves_background_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let mut policy = Policy::default();
    let mut echo = Operation::new("/bin/printf", directory.path());
    echo.arguments = vec![
        Argument::Literal("%s".into()),
        Argument::Parameter("message".into()),
    ];
    echo.parameters
        .insert("message".into(), ["hello".into()].into_iter().collect());
    policy.operations.insert("echo".into(), echo);
    policy.operations.insert(
        "hold".into(),
        operation("exec /bin/sleep 30", directory.path()),
    );
    let mut export = operation(
        "printf wire > \"$TERMINAL_ENGINE_ARTIFACT_DIR/result\"",
        directory.path(),
    );
    export.artifacts.insert("result".into(), "result".into());
    policy.operations.insert("export".into(), export);
    let server = Server::start(policy).await.unwrap();
    let service = server.service();
    let host = Network::direct(crate::SecretKey::generate())
        .bind_execution()
        .await
        .unwrap();
    let device = Network::direct(crate::SecretKey::generate())
        .bind_execution()
        .await
        .unwrap();
    service
        .set_grant(device.id(), grant(&["echo", "hold", "export"]))
        .unwrap();
    let port = host
        .bound_sockets()
        .into_iter()
        .find(|addr| addr.is_ipv4())
        .unwrap()
        .port();
    let address =
        crate::EndpointAddr::from(host.id()).with_ip_addr((Ipv4Addr::LOCALHOST, port).into());
    let stop = CancellationToken::new();
    let listener = {
        let service = service.clone();
        let host = host.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            service.serve(&host, stop).await.unwrap();
        })
    };
    let client = Client::connect(&device, address.clone()).await.unwrap();
    assert_eq!(client.peer(), host.id());
    let environment = client.environment().await.unwrap();
    assert_eq!(environment.operations.len(), 3);
    assert_eq!(environment.limits.as_ref(), Some(service.limits()));
    assert_eq!(
        environment.transport.as_ref(),
        Some(service.transport_config())
    );
    let mut rejected = Command::new("echo", 1);
    rejected
        .parameters
        .insert("message".into(), "not-allowed; /bin/false".into());
    assert!(matches!(
        client.submit(rejected).await,
        Err(Error::Invalid(_))
    ));
    let mut command = Command::new("echo", 1);
    command.parameters.insert("message".into(), "hello".into());
    client.submit(command.clone()).await.unwrap();
    assert_eq!(
        client
            .wait(command.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Succeeded
    );
    assert_eq!(
        client
            .result(command.id)
            .await
            .unwrap()
            .unwrap()
            .stdout
            .bytes,
        b"hello"
    );
    let background = Command::new("hold", 2);
    client.submit(background.clone()).await.unwrap();
    started(&service, background.id).await;
    client.close();
    let reconnect = Client::connect(&device, address.clone()).await.unwrap();
    assert_eq!(
        reconnect.status(background.id).await.unwrap().status,
        Status::Running
    );
    reconnect.cancel(background.id).await.unwrap();
    assert_eq!(
        reconnect
            .wait(background.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Cancelled
    );
    assert_eq!(reconnect.last_sequence().await.unwrap(), 2);
    let page = reconnect.history(None, 1).await.unwrap();
    assert_eq!(page[0].id, background.id);
    assert_eq!(
        reconnect.history(Some(page[0].sequence), 1).await.unwrap()[0].id,
        command.id
    );
    let exported = Command::new("export", 3);
    reconnect.submit(exported.clone()).await.unwrap();
    reconnect
        .wait(exported.id, Duration::from_secs(2))
        .await
        .unwrap();
    let range = reconnect.artifact(exported.id, "result", 0).await.unwrap();
    assert_eq!(range.bytes, b"wire");
    assert_eq!(
        range.artifact.digest.0,
        *blake3::hash(&range.bytes).as_bytes()
    );
    let stranger_endpoint = Network::direct(crate::SecretKey::generate())
        .bind_execution()
        .await
        .unwrap();
    if let Ok(stranger) = Client::connect(&stranger_endpoint, address.clone()).await {
        assert!(stranger.environment().await.is_err());
    }
    service
        .set_grant(stranger_endpoint.id(), grant(&["echo", "hold", "export"]))
        .unwrap();
    let other = Client::connect(&stranger_endpoint, address.clone())
        .await
        .unwrap();
    assert!(other.history(None, 10).await.unwrap().is_empty());
    assert!(matches!(other.status(command.id).await, Err(Error::Denied)));
    assert!(matches!(other.result(command.id).await, Err(Error::Denied)));
    assert!(matches!(
        other.cancel(background.id).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        other.artifact(exported.id, "result", 0).await,
        Err(Error::Denied)
    ));
    // Bypass the current client's outbound policy to exercise server negotiation.
    let legacy = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .relay_mode(iroh::RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    service.set_grant(legacy.id(), grant(&["echo"])).unwrap();
    assert!(
        legacy
            .connect(address.clone(), b"terminal-engine/execution/1")
            .await
            .is_err()
    );
    legacy.close().await;
    let default_endpoint = Network::direct(crate::SecretKey::generate())
        .bind()
        .await
        .unwrap();
    assert!(Client::connect(&default_endpoint, address).await.is_err());
    stop.cancel();
    listener.await.unwrap();
    server.shutdown().await;
    tokio::join!(
        host.close(),
        device.close(),
        stranger_endpoint.close(),
        default_endpoint.close()
    );
}

#[tokio::test]
async fn network_accepts_maximum_allowlisted_json_escaped_parameters() {
    let directory = tempfile::tempdir().unwrap();
    let name = "m".repeat(64);
    let value = "\u{1}".repeat(1024);
    let mut command = Command::new(&name, u64::MAX);
    command.timeout_ms = Some(3_600_000);
    let mut op = Operation::new("/bin/printf", directory.path());
    op.timeout = Duration::from_secs(3600);
    op.arguments.push(Argument::Literal("%s".into()));
    for index in 0..32 {
        let key = format!("{index:064}");
        op.parameters
            .insert(key.clone(), [value.clone()].into_iter().collect());
        op.arguments.push(Argument::Parameter(key.clone()));
        command.parameters.insert(key, value.clone());
    }
    // All bytes need six-byte JSON escaping, beyond the terminal request cap.
    assert!(serde_json::to_vec(&command).unwrap().len() > 128 * 1024);
    let mut policy = Policy::default();
    policy.operations.insert(name.clone(), op);
    let server = Server::start(policy).await.unwrap();
    let service = server.service();
    let host = Network::direct(crate::SecretKey::generate())
        .bind_execution()
        .await
        .unwrap();
    let device = Network::direct(crate::SecretKey::generate())
        .bind_execution()
        .await
        .unwrap();
    service.set_grant(device.id(), grant(&[&name])).unwrap();
    let port = host
        .bound_sockets()
        .into_iter()
        .find(|addr| addr.is_ipv4())
        .unwrap()
        .port();
    let address =
        crate::EndpointAddr::from(host.id()).with_ip_addr((Ipv4Addr::LOCALHOST, port).into());
    let stop = CancellationToken::new();
    let listener = {
        let service = service.clone();
        let host = host.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            service.serve(&host, stop).await.unwrap();
        })
    };
    let client = Client::connect(&device, address).await.unwrap();
    assert_eq!(client.submit(command.clone()).await.unwrap().id, command.id);
    assert_eq!(
        client
            .wait(command.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Succeeded
    );
    let result = client.result(command.id).await.unwrap().unwrap();
    assert_eq!(result.stdout.bytes, vec![1; 32 * 1024]);
    assert!(!result.stdout.truncated);
    stop.cancel();
    listener.await.unwrap();
    server.shutdown().await;
    tokio::join!(host.close(), device.close());
}

#[tokio::test]
async fn artifact_snapshots_never_reuse_previous_or_concurrent_task_directories() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("secret"), b"previous host file").unwrap();
    let mut policy = Policy::default();
    let mut op = operation(
        "if [ \"$1\" = create ]; then printf private > \"$TERMINAL_ENGINE_ARTIFACT_DIR/secret\"; fi",
        directory.path(),
    );
    op.arguments.push(Argument::Literal("operation".into()));
    op.arguments.push(Argument::Parameter("mode".into()));
    op.parameters.insert(
        "mode".into(),
        ["create".into(), "skip".into()].into_iter().collect(),
    );
    op.artifacts.insert("secret".into(), "secret".into());
    policy.operations.insert("snapshot".into(), op);
    let server = Server::start(policy).await.unwrap();
    let service = server.service();
    let first = peer();
    let second = peer();
    service.set_grant(first, grant(&["snapshot"])).unwrap();
    service.set_grant(second, grant(&["snapshot"])).unwrap();
    let mut create = Command::new("snapshot", 1);
    create.parameters.insert("mode".into(), "create".into());
    let mut skip = Command::new("snapshot", 1);
    skip.parameters.insert("mode".into(), "skip".into());
    service.submit(first, create.clone()).unwrap();
    service.submit(second, skip.clone()).unwrap();
    service
        .wait(first, create.id, Duration::from_secs(2))
        .await
        .unwrap();
    service
        .wait(second, skip.id, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(
        service
            .artifact(first, create.id, "secret", 0)
            .unwrap()
            .bytes,
        b"private"
    );
    assert!(
        service
            .result(second, skip.id)
            .unwrap()
            .unwrap()
            .artifacts
            .is_empty()
    );
    assert!(service.artifact(second, skip.id, "secret", 0).is_err());
    assert_eq!(
        std::fs::read(directory.path().join("secret")).unwrap(),
        b"previous host file"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn grant_expiration_cancels_a_running_process_and_denies_reads() {
    let directory = tempfile::tempdir().unwrap();
    let mut policy = Policy::default();
    policy.operations.insert(
        "hold".into(),
        operation("exec /bin/sleep 30", directory.path()),
    );
    let server = Server::start(policy).await.unwrap();
    let service = server.service();
    let owner = peer();
    let mut permission = grant(&["hold"]);
    permission.expires_unix_ms = Some(now_ms() + 50);
    service.set_grant(owner, permission).unwrap();
    let command = Command::new("hold", 1);
    service.submit(owner, command.clone()).unwrap();
    let mut changes = service.shared.state.lock().unwrap().tasks[&command.id]
        .task
        .subscribe();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if changes.borrow_and_update().status.finished() {
                break;
            }
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(changes.borrow().status, Status::Cancelled);
    assert!(matches!(
        service.status(owner, command.id),
        Err(Error::Denied)
    ));
    assert!(matches!(service.environment(owner), Err(Error::Denied)));
    server.shutdown().await;
}

#[tokio::test]
async fn owner_selected_execution_limits_capture_larger_jobs_without_grant_bypass() {
    let directory = tempfile::tempdir().unwrap();
    let mut policy = Policy::default();
    policy.limits.workers = 33;
    policy.limits.queue = 1025;
    policy.limits.history = 1025;
    policy.limits.history_page = 129;
    policy.limits.history_bytes = 257 * 1024 * 1024;
    policy.limits.output_bytes = 1024 * 1024 + 1;
    policy.limits.artifact_bytes = 8 * 1024 * 1024 + 1;
    policy.limits.connections = 65;
    policy.limits.streams_per_connection = 33;
    policy.limits.principals = 1;
    policy.transport.wait_timeout = Duration::from_secs(31);
    let mut export = operation(
        "head -c 1048577 /dev/zero; head -c 8388609 /dev/zero > \"$TERMINAL_ENGINE_ARTIFACT_DIR/large\"",
        directory.path(),
    );
    export.timeout = Duration::from_secs(3601);
    export.artifacts.insert("large".into(), "large".into());
    policy.operations.insert("export".into(), export);
    let expected_limits = policy.limits.clone();
    let expected_transport = policy.transport.clone();
    let server = Server::start(policy).await.unwrap();
    let service = server.service();
    assert_eq!(service.limits(), &expected_limits);
    assert_eq!(service.transport_config(), &expected_transport);
    let owner = peer();
    service.set_grant(owner, grant(&["export"])).unwrap();
    let environment = service.environment(owner).unwrap();
    assert_eq!(environment.limits.as_ref(), Some(&expected_limits));
    assert_eq!(environment.transport.as_ref(), Some(&expected_transport));
    assert_eq!(environment.operations[0].timeout_ms, 3_601_000);
    let command = Command::new("export", 1);
    service.submit(owner, command.clone()).unwrap();
    assert_eq!(
        service
            .wait(owner, command.id, Duration::from_secs(31))
            .await
            .unwrap()
            .status,
        Status::Succeeded
    );
    let result = service.result(owner, command.id).unwrap().unwrap();
    assert_eq!(result.stdout.bytes, vec![0; expected_limits.output_bytes]);
    assert!(!result.stdout.truncated);
    assert_eq!(service.history(owner, None, 129).unwrap()[0].id, command.id);
    let manifest = service
        .artifact_manifest(owner, command.id, "large")
        .unwrap();
    manifest.validate().unwrap();
    assert_eq!(
        manifest.artifact.size,
        expected_limits.artifact_bytes as u64
    );
    let tail = service
        .artifact(owner, command.id, "large", 8 * 1024 * 1024)
        .unwrap();
    manifest.verify_range(&tail).unwrap();
    assert_eq!(tail.bytes, [0]);
    // Capacity changes neither disclose data nor discard revoked replay slots.
    let stranger = peer();
    assert!(matches!(
        service.result(stranger, command.id),
        Err(Error::Denied)
    ));
    service.revoke(owner);
    assert!(matches!(
        service.set_grant(stranger, grant(&["export"])),
        Err(Error::Busy)
    ));
    service.set_grant(owner, grant(&["export"])).unwrap();
    assert_eq!(service.last_sequence(owner).unwrap(), 1);
    server.shutdown().await;
}

#[test]
fn execution_policy_rejects_wire_size_and_accounting_overflow() {
    let mut policy = Policy::default();
    policy.limits.output_bytes = super::super::MAX_OUTPUT_BYTES + 1;
    assert!(matches!(policy.validate(), Err(Error::Invalid(_))));
    let mut policy = Policy::default();
    policy.limits.workers = usize::MAX;
    assert!(matches!(policy.validate(), Err(Error::Invalid(_))));
    let mut policy = Policy::default();
    policy.limits.history_bytes = usize::MAX;
    assert!(matches!(policy.validate(), Err(Error::Invalid(_))));
    let mut policy = Policy::default();
    policy.transport.wait_timeout = Duration::MAX;
    assert!(matches!(policy.validate(), Err(Error::Invalid(_))));
    let mut policy = Policy::default();
    let mut operation = Operation::new("/bin/printf", "/tmp");
    operation.timeout = Duration::MAX;
    policy.operations.insert("overflow".into(), operation);
    assert!(matches!(policy.validate(), Err(Error::Invalid(_))));
}

#[test]
fn execution_policy_checks_worker_handle_layout_without_an_arbitrary_cap() {
    let mut policy = Policy::default();
    let max_workers = isize::MAX as usize / std::mem::size_of::<JoinHandle<()>>();
    policy.limits.workers = max_workers;
    assert!(policy.validate().is_ok());
    for workers in [max_workers + 1, usize::MAX / 2] {
        policy.limits.workers = workers;
        assert!(matches!(policy.validate(), Err(Error::Invalid(_))));
    }
}

#[test]
fn old_environment_replies_do_not_claim_effective_limits() {
    let environment: super::super::Environment = serde_json::from_str(
        r#"{"os":"unix","architecture":"x86_64","engine_version":"old","operations":[]}"#,
    )
    .unwrap();
    assert!(environment.limits.is_none());
    assert!(environment.transport.is_none());
}

#[cfg(feature = "delivery-store")]
#[path = "durable_tests.rs"]
mod durable;

#[tokio::test]
async fn history_pages_keep_newest_owned_tasks_and_apply_the_cursor_before_selection() {
    let mut policy = Policy::default();
    policy.limits.history_page = 3;
    policy
        .operations
        .insert("echo".into(), Operation::new("/bin/printf", "/tmp"));
    let server = Server::start(policy).await.unwrap();
    let service = server.service();
    let owner = peer();
    let other = peer();
    service.set_grant(owner, grant(&["echo"])).unwrap();
    service.set_grant(other, grant(&["echo"])).unwrap();
    for sequence in 1..=10 {
        service
            .submit(owner, Command::new("echo", sequence))
            .unwrap();
        service
            .submit(other, Command::new("echo", sequence + 100))
            .unwrap();
    }
    let sequences = |tasks: Vec<Task>| {
        tasks
            .into_iter()
            .map(|task| task.sequence)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        sequences(service.history(owner, None, 3).unwrap()),
        [10, 9, 8]
    );
    assert_eq!(
        sequences(service.history(owner, Some(8), 3).unwrap()),
        [7, 6, 5]
    );
    assert_eq!(
        sequences(service.history(other, None, 3).unwrap()),
        [110, 109, 108]
    );
    assert!(matches!(
        service.history(owner, None, 4),
        Err(Error::Invalid(_))
    ));
    server.shutdown().await;
}
