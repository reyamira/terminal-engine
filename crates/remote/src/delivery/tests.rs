use super::*;
use std::os::unix::fs::PermissionsExt;

fn record(peer: EndpointId) -> Record {
    Record {
        evidence: Evidence {
            peer,
            id: Uuid::new_v4(),
            process_generation: Uuid::new_v4(),
            session: serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap(),
            share_generation: Uuid::new_v4(),
            created_at_millis: now_millis(),
            state: State::Pending,
            recovery: None,
        },
        fingerprint: [91; 32],
    }
}
fn peer(byte: u8) -> EndpointId {
    crate::SecretKey::from_bytes(&[byte; 32]).public()
}
fn delivered(record: &mut Record) {
    record.evidence.state = State::Accepted {
        receipt: InputReceipt {
            session_id: record.evidence.session,
            start: 3,
            end: 7,
        },
        delivery: InputDelivery {
            accepted_bytes: 4,
            delivered_bytes: 4,
            state: InputDeliveryState::Delivered,
        },
    };
}

#[test]
fn restart_preserves_uncertainty_identity_and_os_delivery_without_replaying() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("delivery.redb");
    let mut pending = record(peer(1));
    {
        let store = Store::open(&path, Options::default()).unwrap();
        assert!(store.reserve(&pending).unwrap().is_none());
    }
    {
        let store = Store::open(&path, Options::default()).unwrap();
        let found = store.get(peer(1), pending.evidence.id).unwrap().unwrap();
        assert_eq!(found, pending.evidence);
        assert_eq!(found.state.stage(), Stage::Pending);
        let mut duplicate = pending.clone();
        duplicate.evidence.process_generation = Uuid::new_v4();
        duplicate.fingerprint = [12; 32];
        let existing = store.reserve(&duplicate).unwrap().unwrap();
        assert_eq!(
            existing.evidence.process_generation,
            pending.evidence.process_generation
        );
        assert_eq!(existing.fingerprint, pending.fingerprint);
        assert!(store.get(peer(2), pending.evidence.id).unwrap().is_none());
        delivered(&mut pending);
        store.update(&pending).unwrap();
    }
    let store = Store::open(&path, Options::default()).unwrap();
    let evidence = store.get(peer(1), pending.evidence.id).unwrap().unwrap();
    assert_eq!(evidence, pending.evidence);
    assert_eq!(evidence.state.stage(), Stage::Delivered);
}

#[test]
fn bounded_retention_pins_in_flight_reservations_and_never_resurrects_evicted_rows() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path().join("delivery.redb"),
        Options {
            max_records: NonZeroUsize::new(1).unwrap(),
            ..Options::default()
        },
    )
    .unwrap();
    let mut first = record(peer(1));
    let second = record(peer(1));
    assert!(store.reserve(&first).unwrap().is_none());
    // A duplicate at capacity must find its reservation, not evict itself.
    assert!(store.reserve(&first).unwrap().is_some());
    assert!(matches!(store.reserve(&second), Err(Error::Busy)));
    assert!(store.get(peer(1), first.evidence.id).unwrap().is_some());
    delivered(&mut first);
    store.update(&first).unwrap();
    assert!(store.reserve(&second).unwrap().is_none());
    assert!(store.get(peer(1), first.evidence.id).unwrap().is_none());
    store.update(&first).unwrap();
    assert!(store.get(peer(1), first.evidence.id).unwrap().is_none());
    assert_eq!(store.list(peer(1)).unwrap(), vec![second.evidence]);
}

#[test]
fn updates_cannot_replace_another_share_generations_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("delivery.redb"), Options::default()).unwrap();
    let pending = record(peer(1));
    store.reserve(&pending).unwrap();
    let mut other_share = pending.clone();
    other_share.evidence.share_generation = Uuid::new_v4();
    delivered(&mut other_share);
    store.update(&other_share).unwrap();
    assert_eq!(
        store.get(peer(1), pending.evidence.id).unwrap().unwrap(),
        pending.evidence,
    );
}

#[test]
fn expiry_and_generation_changes_cannot_be_reported_as_current_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path().join("delivery.redb"),
        Options {
            max_age: Duration::from_secs(1),
            ..Options::default()
        },
    )
    .unwrap();
    let mut old = record(peer(1));
    old.evidence.created_at_millis = now_millis().saturating_sub(2000);
    store.reserve(&old).unwrap();
    assert!(store.get(peer(1), old.evidence.id).unwrap().is_none());
    let mut replacement = old.clone();
    replacement.evidence.created_at_millis = now_millis();
    replacement.evidence.process_generation = Uuid::new_v4();
    store.reserve(&replacement).unwrap();
    delivered(&mut old);
    store.update(&old).unwrap();
    assert_eq!(
        store.get(peer(1), old.evidence.id).unwrap().unwrap(),
        replacement.evidence
    );
}

#[test]
fn journal_refuses_public_files_symlinks_and_hard_links() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("delivery.redb");
    std::fs::write(&path, []).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Store::open(&path, Options::default()).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = dir.path().join("link.redb");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(Store::open(&link, Options::default()).is_err());
    std::fs::remove_file(&link).unwrap();
    std::fs::hard_link(&path, &link).unwrap();
    assert!(Store::open(&path, Options::default()).is_err());
}

#[test]
fn in_flight_expiry_is_pinned_and_cancelled_reservations_release_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path().join("delivery.redb"),
        Options {
            max_records: NonZeroUsize::new(1).unwrap(),
            max_age: Duration::from_secs(1),
        },
    )
    .unwrap();
    let mut pending = record(peer(1));
    pending.evidence.created_at_millis = now_millis().saturating_sub(2000);
    let reservation = store.pin(peer(1), pending.evidence.id);
    store.reserve(&pending).unwrap();
    assert_eq!(
        store.get(peer(1), pending.evidence.id).unwrap().unwrap(),
        pending.evidence
    );
    assert!(matches!(store.reserve(&record(peer(2))), Err(Error::Busy)));
    store.cancel(&pending).unwrap();
    drop(reservation);
    assert!(store.get(peer(1), pending.evidence.id).unwrap().is_none());
    assert!(store.reserve(&record(peer(2))).unwrap().is_none());
}

#[test]
fn generation_recovery_updates_historical_rows_without_rewriting_them() {
    use redb::ReadableTableMetadata;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("delivery.redb");
    let store = Store::open(
        &path,
        Options {
            max_records: NonZeroUsize::new(2).unwrap(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut first = record(peer(1));
    delivered(&mut first);
    let mut second = first.clone();
    second.evidence.id = Uuid::new_v4();
    store.reserve(&first).unwrap();
    store.reserve(&second).unwrap();
    let original = {
        let txn = store.db.begin_read().unwrap();
        let table = txn.open_table(RECORDS).unwrap();
        table
            .get(key(peer(1), first.evidence.id).as_slice())
            .unwrap()
            .unwrap()
            .value()
            .to_vec()
    };
    let mut recovery = Recovery {
        cursor: Cursor {
            session: first.evidence.session,
            sequence: 2,
        },
        share_generation: first.evidence.share_generation,
        checkpoint: Some(CheckpointRef {
            cursor: Cursor {
                session: first.evidence.session,
                sequence: 2,
            },
            id: crate::artifact::Id([7; 32]),
        }),
    };
    store
        .update_recovery(first.evidence.process_generation, &recovery)
        .unwrap();
    for row in [&first, &second] {
        assert_eq!(
            store
                .get(peer(1), row.evidence.id)
                .unwrap()
                .unwrap()
                .recovery,
            Some(recovery.clone())
        );
    }
    recovery.cursor.sequence = 1;
    store
        .update_recovery(first.evidence.process_generation, &recovery)
        .unwrap();
    assert_eq!(
        store
            .get(peer(1), first.evidence.id)
            .unwrap()
            .unwrap()
            .recovery
            .unwrap()
            .cursor
            .sequence,
        2
    );
    {
        let txn = store.db.begin_read().unwrap();
        let table = txn.open_table(RECORDS).unwrap();
        assert_eq!(
            table
                .get(key(peer(1), first.evidence.id).as_slice())
                .unwrap()
                .unwrap()
                .value(),
            original
        );
    }
    // A different process with the same share UUID cannot replace this recovery.
    store.update_recovery(Uuid::new_v4(), &recovery).unwrap();
    assert_eq!(
        store
            .get(peer(1), first.evidence.id)
            .unwrap()
            .unwrap()
            .recovery
            .unwrap()
            .cursor
            .sequence,
        2
    );
    recovery.cursor.session = record(peer(1)).evidence.session;
    assert!(matches!(
        store.update_recovery(first.evidence.process_generation, &recovery),
        Err(Error::Uncertain(_))
    ));
    store.update_recovery(Uuid::new_v4(), &recovery).unwrap();
    {
        let txn = store.db.begin_read().unwrap();
        assert_eq!(txn.open_table(RECOVERY).unwrap().len().unwrap(), 2);
        assert_eq!(txn.open_table(RECOVERY_ORDER).unwrap().len().unwrap(), 2);
    }
    drop(store);
    let store = Store::open(
        &path,
        Options {
            max_records: NonZeroUsize::new(1).unwrap(),
            ..Default::default()
        },
    )
    .unwrap();
    let txn = store.db.begin_read().unwrap();
    assert_eq!(txn.open_table(RECOVERY).unwrap().len().unwrap(), 1);
}

#[test]
fn killed_process_preserves_commits_and_discards_an_interrupted_transaction() {
    use std::{
        io::{BufRead, Read, Write},
        process::{Command, Stdio},
    };

    const CHILD: &str = "TERMINAL_ENGINE_DELIVERY_CRASH";
    if let Some(path) = std::env::var_os(CHILD) {
        let store = Store::open(path, Options::default()).unwrap();
        let pending = record(peer(1));
        let mut accepted = record(peer(1));
        delivered(&mut accepted);
        store.reserve(&pending).unwrap();
        store.reserve(&accepted).unwrap();
        // Keep a real write transaction open when the parent sends SIGKILL.
        let interrupted = record(peer(1));
        let txn = store.db.begin_write().unwrap();
        {
            let mut table = txn.open_table(RECORDS).unwrap();
            let bytes = serde_json::to_vec(&interrupted).unwrap();
            table
                .insert(
                    key(peer(1), interrupted.evidence.id).as_slice(),
                    bytes.as_slice(),
                )
                .unwrap();
        }
        println!(
            "READY {}",
            serde_json::to_string(&[pending, accepted, interrupted]).unwrap()
        );
        std::io::stdout().flush().unwrap();
        let _ = std::io::stdin().read(&mut [0]);
        panic!("crash child must be killed before dropping its database");
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("delivery.redb");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "delivery::tests::killed_process_preserves_commits_and_discards_an_interrupted_transaction",
            "--nocapture",
        ])
        .env(CHILD, &path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
    let records: Vec<Record> = loop {
        let mut line = String::new();
        assert_ne!(
            output.read_line(&mut line).unwrap(),
            0,
            "crash child exited before ready"
        );
        if let Some(json) = line.strip_prefix("READY ") {
            break serde_json::from_str(json).unwrap();
        }
    };
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let store = Store::open(&path, Options::default()).unwrap();
    for record in &records[..2] {
        let found = store.get(peer(1), record.evidence.id).unwrap().unwrap();
        assert_eq!(found, record.evidence);
        assert!(store.reserve(record).unwrap().is_some());
        assert!(store.get(peer(2), record.evidence.id).unwrap().is_none());
    }
    assert!(
        store
            .get(peer(1), records[2].evidence.id)
            .unwrap()
            .is_none()
    );
    assert_eq!(store.list(peer(1)).unwrap().len(), 2);
}
