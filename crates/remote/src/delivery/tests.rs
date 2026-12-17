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
    let fingerprint_key;
    {
        let store = Store::open(&path, Options::default()).unwrap();
        fingerprint_key = store.fingerprint_key;
        assert!(store.reserve(&pending).unwrap().is_none());
    }
    {
        let store = Store::open(&path, Options::default()).unwrap();
        assert_eq!(store.fingerprint_key, fingerprint_key);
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
