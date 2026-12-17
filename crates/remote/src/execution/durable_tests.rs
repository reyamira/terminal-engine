use super::*;

fn durable_policy(directory: &std::path::Path) -> Policy {
    let mut policy = Policy::default();
    policy.limits.workers = 1;
    let mut record = operation(
        "printf x >> calls; printf output; printf snapshot > \"$TERMINAL_ENGINE_ARTIFACT_DIR/out\"",
        directory,
    );
    record.artifacts.insert("out".into(), "out".into());
    policy.operations.insert("record".into(), record);
    policy
}

#[tokio::test]
async fn durable_restart_retains_results_artifacts_and_requires_current_grants() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("execution.redb");
    let policy = durable_policy(directory.path());
    let owner = peer();
    let other = peer();
    let command = Command::new("record", 1);
    let server = Server::start_durable(policy.clone(), &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["record"])).unwrap();
    service.submit(owner, command.clone()).unwrap();
    let task = service
        .wait(owner, command.id, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(task.status, Status::Succeeded);
    let result = service.result(owner, command.id).unwrap().unwrap();
    let manifest = service.artifact_manifest(owner, command.id, "out").unwrap();
    server.shutdown().await;
    drop(service);

    let server = Server::start_durable(policy, &path).await.unwrap();
    let service = server.service();
    assert!(matches!(
        service.status(owner, command.id),
        Err(Error::Denied)
    ));
    assert!(matches!(service.last_sequence(owner), Err(Error::Denied)));
    let mut restricted = grant(&["record"]);
    restricted.artifacts = false;
    service.set_grant(owner, restricted).unwrap();
    service.set_grant(other, grant(&["record"])).unwrap();
    assert_eq!(service.status(owner, command.id).unwrap(), task);
    assert_eq!(
        service.history(owner, None, 10).unwrap(),
        vec![task.clone()]
    );
    assert_eq!(service.last_sequence(owner).unwrap(), 1);
    let restricted_result = service.result(owner, command.id).unwrap().unwrap();
    assert_eq!(restricted_result.stdout, result.stdout);
    assert!(restricted_result.artifacts.is_empty());
    assert!(matches!(
        service.artifact_manifest(owner, command.id, "out"),
        Err(Error::Denied)
    ));
    assert!(matches!(
        service.status(other, command.id),
        Err(Error::Denied)
    ));
    assert!(matches!(
        service.result(other, command.id),
        Err(Error::Denied)
    ));
    assert!(service.history(other, None, 10).unwrap().is_empty());
    assert_eq!(service.submit(owner, command.clone()).unwrap(), task);
    let mut changed = command.clone();
    changed.sequence = 2;
    assert!(matches!(service.submit(owner, changed), Err(Error::Denied)));
    assert!(matches!(
        service.submit(owner, Command::new("record", 1)),
        Err(Error::Invalid(_))
    ));

    service.set_grant(owner, grant(&["record"])).unwrap();
    assert_eq!(service.result(owner, command.id).unwrap().unwrap(), result);
    let restored = service.artifact_manifest(owner, command.id, "out").unwrap();
    assert_eq!(restored.artifact, manifest.artifact);
    assert_eq!(restored.chunks, manifest.chunks);
    assert_eq!(
        service.artifact(owner, command.id, "out", 0).unwrap().bytes,
        b"snapshot"
    );
    service.revoke(owner);
    assert!(matches!(
        service.status(owner, command.id),
        Err(Error::Denied)
    ));
    assert!(matches!(
        service.result(owner, command.id),
        Err(Error::Denied)
    ));
    assert!(matches!(
        service.history(owner, None, 10),
        Err(Error::Denied)
    ));
    assert!(matches!(
        service.artifact(owner, command.id, "out", 0),
        Err(Error::Denied)
    ));
    assert!(matches!(service.submit(owner, command), Err(Error::Denied)));
    assert_eq!(std::fs::read(directory.path().join("calls")).unwrap(), b"x");
    server.shutdown().await;
}

#[tokio::test]
async fn durable_eviction_and_smaller_restart_limits_preserve_sequence_protection() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("execution.redb");
    let mut policy = durable_policy(directory.path());
    policy.limits.history = 2;
    let owner = peer();
    let server = Server::start_durable(policy.clone(), &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["record"])).unwrap();
    let mut commands = Vec::new();
    for sequence in 1..=3 {
        let command = Command::new("record", sequence);
        service.submit(owner, command.clone()).unwrap();
        assert_eq!(
            service
                .wait(owner, command.id, Duration::from_secs(2))
                .await
                .unwrap()
                .status,
            Status::Succeeded
        );
        commands.push(command);
    }
    assert!(matches!(
        service.status(owner, commands[0].id),
        Err(Error::Denied)
    ));
    server.shutdown().await;
    drop(service);
    policy.limits.history = 1;
    let server = Server::start_durable(policy.clone(), &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["record"])).unwrap();
    assert_eq!(service.last_sequence(owner).unwrap(), 3);
    assert!(matches!(
        service.artifact(owner, commands[1].id, "out", 0),
        Err(Error::Denied)
    ));
    assert_eq!(
        service.history(owner, None, 10).unwrap()[0].id,
        commands[2].id
    );
    assert_eq!(
        service
            .artifact(owner, commands[2].id, "out", 0)
            .unwrap()
            .bytes,
        b"snapshot"
    );
    for command in &commands[..2] {
        assert!(matches!(
            service.submit(owner, command.clone()),
            Err(Error::Invalid(_))
        ));
    }
    service.revoke(owner);
    server.shutdown().await;
    drop(service);
    let server = Server::start_durable(policy, &path).await.unwrap();
    let service = server.service();
    assert!(matches!(
        service.history(owner, None, 10),
        Err(Error::Denied)
    ));
    service.set_grant(owner, grant(&["record"])).unwrap();
    assert_eq!(service.last_sequence(owner).unwrap(), 3);
    assert!(matches!(
        service.submit(owner, commands[0].clone()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        std::fs::read(directory.path().join("calls")).unwrap(),
        b"xxx"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn durable_restart_applies_smaller_payload_retention_before_loading_artifacts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("execution.redb");
    let mut policy = durable_policy(directory.path());
    policy.limits.output_bytes = 8;
    policy.limits.artifact_bytes = 8;
    policy.limits.history_bytes = 42;
    let owner = peer();
    let server = Server::start_durable(policy.clone(), &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["record"])).unwrap();
    let mut commands = Vec::new();
    for sequence in 1..=3 {
        let command = Command::new("record", sequence);
        service.submit(owner, command.clone()).unwrap();
        assert_eq!(
            service
                .wait(owner, command.id, Duration::from_secs(2))
                .await
                .unwrap()
                .status,
            Status::Succeeded
        );
        commands.push(command);
    }
    assert_eq!(service.history(owner, None, 10).unwrap().len(), 3);
    server.shutdown().await;
    drop(service);
    policy.limits.history_bytes = 24;
    let server = Server::start_durable(policy, &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["record"])).unwrap();
    let history = service.history(owner, None, 10).unwrap();
    assert_eq!(
        history.iter().map(|task| task.id).collect::<Vec<_>>(),
        vec![commands[2].id]
    );
    assert_eq!(
        service
            .result(owner, commands[2].id)
            .unwrap()
            .unwrap()
            .stdout
            .bytes,
        b"output"
    );
    assert_eq!(
        service
            .artifact(owner, commands[2].id, "out", 0)
            .unwrap()
            .bytes,
        b"snapshot"
    );
    for command in &commands[..2] {
        assert!(matches!(
            service.result(owner, command.id),
            Err(Error::Denied)
        ));
        assert!(matches!(
            service.artifact(owner, command.id, "out", 0),
            Err(Error::Denied)
        ));
        assert!(matches!(
            service.submit(owner, command.clone()),
            Err(Error::Invalid(_))
        ));
    }
    assert_eq!(service.last_sequence(owner).unwrap(), 3);
    server.shutdown().await;
}

fn crash_policy(directory: &std::path::Path) -> Policy {
    let mut policy = Policy::default();
    policy.limits.workers = 1;
    // This is only run inside the owned child test process. The shell exits after
    // killing its supervisor, without leaving a long-lived task behind.
    policy.operations.insert(
        "crash".into(),
        operation("printf x >> calls; kill -KILL \"$PPID\"", directory),
    );
    policy
}

#[tokio::test]
#[ignore = "owned subprocess fixture for durable_crash_marks_all_reservations_interrupted"]
async fn durable_crash_child() {
    let directory = PathBuf::from(std::env::var_os("TERMINAL_ENGINE_EXECUTION_CRASH_DIR").unwrap());
    let owner = crate::SecretKey::from_bytes(&[93; 32]).public();
    let server = Server::start_durable(crash_policy(&directory), directory.join("execution.redb"))
        .await
        .unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["crash"])).unwrap();
    // The current-thread runtime cannot start workers until both reservations
    // commit and this test yields. One task starts; the other remains queued.
    for sequence in 1..=2 {
        let mut command = Command::new("crash", sequence);
        command.id = Uuid::from_u128(sequence as u128);
        service.submit(owner, command).unwrap();
    }
    std::future::pending::<()>().await;
}

#[tokio::test]
async fn durable_crash_marks_all_reservations_interrupted_without_replay() {
    use std::os::unix::process::ExitStatusExt;
    let directory = tempfile::tempdir().unwrap();
    let child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "execution::service::tests::durable::durable_crash_child",
            "--ignored",
        ])
        .env("TERMINAL_ENGINE_EXECUTION_CRASH_DIR", directory.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap()
        .status;
    assert_eq!(
        status.signal(),
        Some(9),
        "fixture must crash after the side effect"
    );
    assert_eq!(std::fs::read(directory.path().join("calls")).unwrap(), b"x");
    let owner = crate::SecretKey::from_bytes(&[93; 32]).public();
    for _ in 0..2 {
        let server = Server::start_durable(
            crash_policy(directory.path()),
            directory.path().join("execution.redb"),
        )
        .await
        .unwrap();
        let service = server.service();
        assert!(matches!(service.last_sequence(owner), Err(Error::Denied)));
        service.set_grant(owner, grant(&["crash"])).unwrap();
        assert_eq!(service.last_sequence(owner).unwrap(), 2);
        assert_eq!(service.history(owner, None, 10).unwrap().len(), 2);
        for sequence in 1..=2 {
            let mut command = Command::new("crash", sequence);
            command.id = Uuid::from_u128(sequence as u128);
            assert_eq!(
                service.submit(owner, command.clone()).unwrap().status,
                Status::Interrupted
            );
            let result = service.result(owner, command.id).unwrap().unwrap();
            assert_eq!(result.status, Status::Interrupted);
            assert!(result.exit_code.is_none());
            assert!(
                result
                    .errors
                    .iter()
                    .any(|error| error.contains("side effects may have occurred"))
            );
        }
        assert!(matches!(
            service.submit(owner, Command::new("crash", 2)),
            Err(Error::Invalid(_))
        ));
        server.shutdown().await;
        drop(service);
    }
    assert_eq!(std::fs::read(directory.path().join("calls")).unwrap(), b"x");
}

#[tokio::test]
async fn durable_journal_rejects_unsafe_files_and_concurrent_owners() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("execution.redb");
    let link = directory.path().join("linked.redb");
    let policy = durable_policy(directory.path());
    let server = Server::start_durable(policy.clone(), &path).await.unwrap();
    assert!(Server::start_durable(policy.clone(), &path).await.is_err());
    server.shutdown().await;
    symlink(&path, &link).unwrap();
    assert!(Server::start_durable(policy.clone(), &link).await.is_err());
    std::fs::remove_file(&link).unwrap();
    std::fs::hard_link(&path, &link).unwrap();
    assert!(Server::start_durable(policy.clone(), &path).await.is_err());
    std::fs::remove_file(link).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Server::start_durable(policy, &path).await.is_err());
}

fn fail_journal_writes(service: &Service) {
    service
        .shared
        .state
        .lock()
        .unwrap()
        .journal
        .as_ref()
        .unwrap()
        .fail_writes();
}

#[tokio::test]
async fn durable_shutdown_releases_journal_with_live_services_and_deadlines() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("execution.redb");
    let mut policy = durable_policy(directory.path());
    policy.operations.insert(
        "hold".into(),
        operation("exec /bin/sleep 30", directory.path()),
    );
    let owner = peer();
    let server = Server::start_durable(policy.clone(), &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["hold"])).unwrap();
    let running = Command::new("hold", 1);
    service.submit(owner, running.clone()).unwrap();
    started(&service, running.id).await;
    let queued = Command::new("hold", 2);
    service.submit(owner, queued.clone()).unwrap();
    server.shutdown().await;
    assert!(matches!(
        service.submit(owner, Command::new("hold", 3)),
        Err(Error::Denied)
    ));
    // Keep the old shared state alive, as a detached deadline task can.
    let restarted = Server::start_durable(policy, &path).await.unwrap();
    let recovered = restarted.service();
    recovered.set_grant(owner, grant(&["hold"])).unwrap();
    for command in [running, queued] {
        assert_eq!(
            recovered.submit(owner, command).unwrap().status,
            Status::Cancelled
        );
    }
    assert_eq!(recovered.last_sequence(owner).unwrap(), 2);
    restarted.shutdown().await;
    drop(service);
}

#[tokio::test]
async fn durable_reservation_write_failure_fails_closed_without_execution() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("execution.redb");
    let policy = durable_policy(directory.path());
    let owner = peer();
    let server = Server::start_durable(policy.clone(), &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["record"])).unwrap();
    let completed = Command::new("record", 1);
    service.submit(owner, completed.clone()).unwrap();
    assert_eq!(
        service
            .wait(owner, completed.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Succeeded
    );
    fail_journal_writes(&service);
    let rejected = Command::new("record", 2);
    assert!(matches!(
        service.submit(owner, rejected.clone()),
        Err(Error::Uncertain(_))
    ));
    assert!(matches!(
        service.submit(owner, Command::new("record", 3)),
        Err(Error::Uncertain(_))
    ));
    assert_eq!(service.last_sequence(owner).unwrap(), 1);
    assert!(matches!(
        service.status(owner, rejected.id),
        Err(Error::Denied)
    ));
    server.shutdown().await;

    let restarted = Server::start_durable(policy, &path).await.unwrap();
    let recovered = restarted.service();
    recovered.set_grant(owner, grant(&["record"])).unwrap();
    assert_eq!(recovered.last_sequence(owner).unwrap(), 1);
    assert_eq!(
        recovered.submit(owner, completed).unwrap().status,
        Status::Succeeded
    );
    assert!(matches!(
        recovered.status(owner, rejected.id),
        Err(Error::Denied)
    ));
    assert_eq!(std::fs::read(directory.path().join("calls")).unwrap(), b"x");
    // A failed reservation did not run or consume its sequence.
    recovered.submit(owner, rejected.clone()).unwrap();
    assert_eq!(
        recovered
            .wait(owner, rejected.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Succeeded
    );
    assert_eq!(
        std::fs::read(directory.path().join("calls")).unwrap(),
        b"xx"
    );
    restarted.shutdown().await;
    drop(service);
}

#[tokio::test]
async fn durable_finish_write_failure_recovers_interrupted_without_replay() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("execution.redb");
    let policy = durable_policy(directory.path());
    let owner = peer();
    let server = Server::start_durable(policy.clone(), &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["record"])).unwrap();
    let completed = Command::new("record", 1);
    let queued = Command::new("record", 2);
    // No worker can run before this current-thread test yields.
    service.submit(owner, completed.clone()).unwrap();
    service.submit(owner, queued.clone()).unwrap();
    fail_journal_writes(&service);
    assert_eq!(
        service
            .wait(owner, completed.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Succeeded
    );
    assert!(
        service
            .result(owner, completed.id)
            .unwrap()
            .unwrap()
            .errors
            .iter()
            .any(|error| error.contains("completion is not durable"))
    );
    assert_eq!(
        service
            .wait(owner, queued.id, Duration::from_secs(2))
            .await
            .unwrap()
            .status,
        Status::Cancelled
    );
    assert!(matches!(
        service.submit(owner, Command::new("record", 3)),
        Err(Error::Uncertain(_))
    ));
    server.shutdown().await;
    for _ in 0..2 {
        let restarted = Server::start_durable(policy.clone(), &path).await.unwrap();
        let recovered = restarted.service();
        recovered.set_grant(owner, grant(&["record"])).unwrap();
        assert_eq!(recovered.last_sequence(owner).unwrap(), 2);
        for command in [&completed, &queued] {
            assert_eq!(
                recovered.submit(owner, command.clone()).unwrap().status,
                Status::Interrupted
            );
            assert_eq!(
                recovered.result(owner, command.id).unwrap().unwrap().status,
                Status::Interrupted
            );
        }
        assert!(matches!(
            recovered.submit(owner, Command::new("record", 2)),
            Err(Error::Invalid(_))
        ));
        restarted.shutdown().await;
    }
    assert_eq!(std::fs::read(directory.path().join("calls")).unwrap(), b"x");
    drop(service);
}

#[tokio::test]
async fn durable_recovery_does_not_write_unchanged_terminal_records() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("execution.redb");
    let policy = durable_policy(directory.path());
    let owner = peer();
    let server = Server::start_durable(policy.clone(), &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["record"])).unwrap();
    let command = Command::new("record", 1);
    service.submit(owner, command.clone()).unwrap();
    let task = service
        .wait(owner, command.id, Duration::from_secs(2))
        .await
        .unwrap();
    let result = service.result(owner, command.id).unwrap().unwrap();
    server.shutdown().await;
    let journal = crate::execution::durable::Journal::open(&path).unwrap();
    journal.fail_writes();
    let recovery = journal.recover(&policy.limits).unwrap();
    assert_eq!(recovery.peers, vec![(owner, 1)]);
    assert_eq!(recovery.tasks[0].0.task, task);
    assert_eq!(recovery.tasks[0].0.result.as_ref(), Some(&result));
    assert_eq!(recovery.tasks[0].1[0].1, b"snapshot");
}

#[tokio::test]
async fn durable_recovery_write_failure_releases_journal_without_replay() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("execution.redb");
    let policy = durable_policy(directory.path());
    let owner = peer();
    let command = Command::new("record", 1);
    let task = Task {
        id: command.id,
        sequence: command.sequence,
        operation: command.operation.clone(),
        status: Status::Queued,
        submitted_unix_ms: now_ms(),
        started_unix_ms: None,
        finished_unix_ms: None,
    };
    let journal = crate::execution::durable::Journal::open(&path).unwrap();
    journal.reserve(owner, &command, &task).unwrap();
    journal.fail_writes();
    assert!(matches!(
        State::recover(journal, &policy.limits),
        Err(Error::Uncertain(_))
    ));
    // Failed startup must release the file and never execute the reservation.
    let server = Server::start_durable(policy, &path).await.unwrap();
    let service = server.service();
    service.set_grant(owner, grant(&["record"])).unwrap();
    assert_eq!(service.last_sequence(owner).unwrap(), 1);
    assert_eq!(
        service.submit(owner, command).unwrap().status,
        Status::Interrupted
    );
    assert!(!directory.path().join("calls").exists());
    server.shutdown().await;
}
