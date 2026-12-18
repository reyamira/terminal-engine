use super::*;

fn reservation() -> (EndpointId, Command, Task) {
    let peer = crate::SecretKey::generate().public();
    let command = Command::new("operation", 1);
    let task = Task {
        id: command.id,
        sequence: command.sequence,
        operation: command.operation.clone(),
        status: Status::Queued,
        submitted_unix_ms: now_ms(),
        started_unix_ms: None,
        finished_unix_ms: None,
    };
    (peer, command, task)
}

#[test]
fn unknown_and_incomplete_execution_schemas_cannot_reset_sequence_protection() {
    const FUTURE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("execution-tasks-v2");
    for future in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("execution.redb");
        let journal = Journal::open(&path).unwrap();
        let (peer, command, task) = reservation();
        journal.reserve(peer, &command, &task).unwrap();
        let txn = journal.0.begin_write().unwrap();
        if future {
            txn.open_table(FUTURE).unwrap();
        } else {
            txn.delete_table(ARTIFACTS).unwrap();
        }
        txn.commit().unwrap();
        drop(journal);
        assert!(matches!(Journal::open(&path), Err(Error::Uncertain(_))));
        let db = Database::builder()
            .create_with_backend(FileBackend::new(
                File::options().read(true).write(true).open(&path).unwrap(),
            ))
            .unwrap();
        let txn = db.begin_write().unwrap();
        assert!(
            txn.open_table(PEERS)
                .unwrap()
                .get(peer.as_bytes().as_slice())
                .unwrap()
                .is_some()
        );
        assert!(
            txn.open_table(TASKS)
                .unwrap()
                .get(command.id.as_bytes().as_slice())
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn malformed_completion_or_future_record_never_becomes_recovered_success() {
    for corruption in [
        "completion_time",
        "result_status",
        "zero_sequence",
        "future_field",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let journal = Journal::open(&directory.path().join("execution.redb")).unwrap();
        let (peer, command, mut task) = reservation();
        journal.reserve(peer, &command, &task).unwrap();
        task.status = Status::Succeeded;
        task.finished_unix_ms = Some(now_ms());
        let result = service::empty_result(Status::Succeeded);
        let mut value: serde_json::Value =
            serde_json::from_slice(&encode(peer, &command, &task, Some(&result)).unwrap()).unwrap();
        match corruption {
            "completion_time" => value["task"]["finished_unix_ms"] = serde_json::Value::Null,
            "result_status" => value["result"]["status"] = "failed".into(),
            "zero_sequence" => {
                value["command"]["sequence"] = 0.into();
                value["task"]["sequence"] = 0.into();
            }
            _ => value["future_authority"] = true.into(),
        }
        let bytes = serde_json::to_vec(&value).unwrap();
        let txn = journal.0.begin_write().unwrap();
        txn.open_table(TASKS)
            .unwrap()
            .insert(command.id.as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
        txn.commit().unwrap();
        assert!(matches!(
            journal.recover(&Limits::default()),
            Err(Error::Uncertain(_))
        ));
        let txn = journal.0.begin_write().unwrap();
        let table = txn.open_table(TASKS).unwrap();
        assert_eq!(
            table
                .get(command.id.as_bytes().as_slice())
                .unwrap()
                .unwrap()
                .value(),
            bytes
        );
    }
}

#[test]
fn changed_artifact_payload_fails_closed_before_recovery_returns_data() {
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::open(&directory.path().join("execution.redb")).unwrap();
    let (peer, command, mut task) = reservation();
    journal.reserve(peer, &command, &task).unwrap();
    task.status = Status::Succeeded;
    task.finished_unix_ms = Some(now_ms());
    let bytes = b"original".to_vec();
    let artifact = Artifact {
        name: "snapshot".into(),
        size: bytes.len() as u64,
        digest: crate::artifact::digest(&bytes),
    };
    let mut result = service::empty_result(Status::Succeeded);
    result.artifacts.push(artifact.clone());
    journal
        .finish(peer, &command, &task, &result, &[(artifact, bytes)], &[])
        .unwrap();
    let txn = journal.0.begin_write().unwrap();
    txn.open_table(ARTIFACTS)
        .unwrap()
        .insert(
            artifact_key(command.id, 0).as_slice(),
            b"modified".as_slice(),
        )
        .unwrap();
    txn.commit().unwrap();
    assert!(matches!(
        journal.recover(&Limits::default()),
        Err(Error::Uncertain(_))
    ));
}

#[test]
fn recovered_sequences_are_unique_per_principal_not_across_principals() {
    for same_principal in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let journal = Journal::open(&directory.path().join("execution.redb")).unwrap();
        let (first, command, task) = reservation();
        journal.reserve(first, &command, &task).unwrap();
        let (second, command, task) = reservation();
        journal
            .reserve(if same_principal { first } else { second }, &command, &task)
            .unwrap();
        let recovered = journal.recover(&Limits::default());
        if same_principal {
            assert!(matches!(recovered, Err(Error::Uncertain(_))));
        } else {
            assert_eq!(recovered.unwrap().tasks.len(), 2);
        }
    }
}

#[test]
fn recovery_accepts_owner_capacity_above_legacy_bound_and_applies_smaller_history() {
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::open(&directory.path().join("execution.redb")).unwrap();
    let (peer, mut command, mut task) = reservation();
    let txn = journal.0.begin_write().unwrap();
    {
        let mut peers = txn.open_table(PEERS).unwrap();
        peers
            .insert(
                peer.as_bytes().as_slice(),
                serde_json::to_vec(&(peer, 2081u64)).unwrap().as_slice(),
            )
            .unwrap();
        let mut tasks = txn.open_table(TASKS).unwrap();
        for sequence in 1..=2081u64 {
            command.id = Uuid::from_u128(sequence as u128);
            command.sequence = sequence;
            task.id = command.id;
            task.sequence = sequence;
            tasks
                .insert(
                    command.id.as_bytes().as_slice(),
                    encode(peer, &command, &task, None).unwrap().as_slice(),
                )
                .unwrap();
        }
    }
    txn.commit().unwrap();
    let mut limits = Limits::default();
    limits.queue = 2081;
    limits.history = 2;
    let recovery = journal.recover(&limits).unwrap();
    assert_eq!(recovery.peers, [(peer, 2081)]);
    let sequences: Vec<_> = recovery
        .tasks
        .iter()
        .map(|(record, _)| {
            assert_eq!(record.task.status, Status::Interrupted);
            record.command.sequence
        })
        .collect();
    assert_eq!(sequences, [2080, 2081]);
}
