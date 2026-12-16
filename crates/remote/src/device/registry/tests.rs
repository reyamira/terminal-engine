use super::*;
use crate::{Access, read_key};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        grant: super::super::Grant {
            access: Access::READ_ONLY,
            session: None,
            expires: None,
        },
    }
}

fn setup() -> (tempfile::TempDir, PathBuf, Registry, EndpointAddr) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("device");
    initialize(&dir).unwrap();
    let id = read_key(&dir.join("device.key")).unwrap().public();
    let registry = Registry::open(&dir).unwrap();
    (root, dir, registry, EndpointAddr::new(id))
}

#[test]
fn private_initialization_never_overwrites_keys() {
    let (_root, dir, _registry, address) = setup();
    assert_ne!(
        address.id,
        read_key(&dir.join("owner.key")).unwrap().public()
    );
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for file in ["device.key", "owner.key", "registry.json"] {
        assert_eq!(
            fs::metadata(dir.join(file)).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(initialize(&dir).is_err());
    assert_eq!(
        read_key(&dir.join("device.key")).unwrap().public(),
        address.id
    );
}

#[test]
fn consumed_ticket_cannot_replay_after_reopen() {
    let (_root, dir, registry, address) = setup();
    let ticket = registry
        .invite(address.clone(), identity("phone"), 60, true)
        .unwrap();
    assert_eq!(destination(&ticket).unwrap().id, address.id);
    let first = SecretKey::generate().public();
    let second = SecretKey::generate().public();
    assert!(registry.redeem(first, &ticket).unwrap());
    let reopened = Registry::open(&dir).unwrap();
    assert!(matches!(
        reopened.redeem(second, &ticket),
        Err(Error::Denied)
    ));
    assert_eq!(reopened.snapshot().devices[&first].name, "phone");
    // Ticket lifetime limits redemption, not an explicitly unlimited grant.
    assert_eq!(reopened.snapshot().devices[&first].grant.expires, None);
}

#[test]
fn concurrent_redemption_has_exactly_one_winner() {
    let (_root, dir, registry, address) = setup();
    let ticket = registry
        .invite(address, identity("phone"), 60, true)
        .unwrap();
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| registry.redeem(SecretKey::generate().public(), &ticket));
        let second = scope.spawn(|| registry.redeem(SecretKey::generate().public(), &ticket));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Ok(true)))
            .count(),
        1
    );
    assert_eq!(Registry::open(&dir).unwrap().snapshot().devices.len(), 1);
}

#[test]
fn interactive_consent_and_existing_approvals_are_not_bypassed() {
    let (_root, dir, registry, address) = setup();
    let peer = SecretKey::generate().public();
    let ticket = registry
        .invite(address.clone(), identity("pending"), 60, false)
        .unwrap();
    assert!(!registry.redeem(peer, &ticket).unwrap());
    assert!(!registry.snapshot().devices.contains_key(&peer));
    assert!(registry.app(peer, Some(identity("app"))).is_err());
    let reopened = Registry::open(&dir).unwrap();
    reopened.approve(peer).unwrap();
    let ticket = reopened
        .invite(address, identity("replacement"), 60, true)
        .unwrap();
    assert!(matches!(reopened.redeem(peer, &ticket), Err(Error::Denied)));
    assert_eq!(reopened.snapshot().devices[&peer].name, "pending");
    assert!(reopened.app(peer, Some(identity("app"))).is_err());
    reopened.device(peer, None).unwrap();
    reopened.app(peer, Some(identity("app"))).unwrap();
    assert!(reopened.device(peer, Some(identity("device"))).is_err());
}

#[test]
fn expired_tickets_and_grants_fail_closed() {
    let (_root, dir, registry, address) = setup();
    let ticket = registry
        .invite(address.clone(), identity("expired"), 60, true)
        .unwrap();
    registry
        .change(|state| {
            state
                .invitations
                .get_mut(&ticket_hash(&ticket))
                .unwrap()
                .expires = now();
            Ok(())
        })
        .unwrap();
    let reopened = Registry::open(&dir).unwrap();
    assert!(matches!(
        reopened.redeem(SecretKey::generate().public(), &ticket),
        Err(Error::Denied)
    ));
    let mut expired = identity("expired grant");
    expired.grant.expires = Some(now());
    assert!(reopened.invite(address.clone(), expired, 60, true).is_err());
    assert!(
        reopened
            .invite(address, identity("zero lifetime"), 0, true)
            .is_err()
    );
}

#[test]
fn local_keys_cannot_be_enrolled_and_host_addresses_must_match() {
    let (_root, dir, registry, address) = setup();
    for id in [
        address.id,
        read_key(&dir.join("owner.key")).unwrap().public(),
    ] {
        assert!(registry.device(id, Some(identity("local"))).is_err());
        assert!(registry.app(id, Some(identity("local"))).is_err());
    }
    let wrong_id = SecretKey::generate().public();
    assert!(
        registry
            .host(
                wrong_id,
                Some(Contact {
                    name: "wrong host".into(),
                    addr: address
                })
            )
            .is_err()
    );
}

#[test]
fn backup_rotation_and_recovery_do_not_restore_revoked_grants() {
    let (root, dir, registry, address) = setup();
    let approved = SecretKey::generate().public();
    let app = SecretKey::generate().public();
    registry.device(approved, Some(identity("phone"))).unwrap();
    registry.app(app, Some(identity("editor"))).unwrap();
    registry
        .host(
            address.id,
            Some(Contact {
                name: "saved".into(),
                addr: address.clone(),
            }),
        )
        .unwrap();
    let ticket = registry
        .invite(address.clone(), identity("unused"), 60, true)
        .unwrap();
    let backup_path = root.path().join("backup");
    let revoked_before = SecretKey::generate().public();
    registry.device(revoked_before, None).unwrap();
    let new_id = rotate(&dir, &backup_path).unwrap();
    assert_ne!(new_id, address.id);
    let rotated = Registry::open(&dir).unwrap();
    assert!(rotated.snapshot().devices.contains_key(&approved));
    assert!(rotated.is_revoked(revoked_before));
    // This tombstone is absent from the older backup.
    let revoked_later = SecretKey::generate().public();
    rotated.device(revoked_later, None).unwrap();
    assert!(
        rotated
            .redeem(SecretKey::generate().public(), &ticket)
            .is_err()
    );
    assert!(backup(&dir, &backup_path).is_err());
    let previous_owner = read_key(&backup_path.join("owner.key")).unwrap().public();
    assert_eq!(recover(&dir, &backup_path).unwrap(), address.id);
    let restored = Registry::open(&dir).unwrap();
    assert!(restored.snapshot().devices.is_empty());
    assert!(restored.snapshot().apps.is_empty());
    assert!(restored.snapshot().pending.is_empty());
    assert!(restored.is_revoked(approved));
    assert!(restored.is_revoked(revoked_later));
    assert!(restored.is_revoked(SecretKey::generate().public()));
    assert_eq!(restored.snapshot().hosts[&address.id].name, "saved");
    assert_ne!(
        read_key(&dir.join("owner.key")).unwrap().public(),
        previous_owner
    );
    assert!(
        restored
            .redeem(SecretKey::generate().public(), &ticket)
            .is_err()
    );
    restored
        .device(approved, Some(identity("approved again")))
        .unwrap();
    assert!(!restored.is_revoked(approved));
    let lost = root.path().join("lost");
    assert_eq!(recover(&lost, &backup_path).unwrap(), address.id);
}

#[test]
fn unsafe_storage_and_nested_backups_are_rejected() {
    let (root, dir, _registry, _address) = setup();
    assert!(backup(&dir, &dir.join("nested")).is_err());
    let unrelated = dir.join("unrelated");
    fs::write(&unrelated, b"keep").unwrap();
    assert!(rotate(&dir, &root.path().join("rotation-backup")).is_err());
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
    fs::remove_file(&unrelated).unwrap();
    let link = root.path().join("link");
    symlink(&dir, &link).unwrap();
    assert!(Registry::open(&link).is_err());
    let state = dir.join("registry.json");
    let hard_link = root.path().join("state-link");
    fs::hard_link(&state, &hard_link).unwrap();
    assert!(Registry::open(&dir).is_err());
    fs::remove_file(hard_link).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Registry::open(&dir).is_err());
}

#[test]
fn revocation_survives_restart_until_new_explicit_consent() {
    let (_root, dir, registry, address) = setup();
    let peer = SecretKey::generate().public();
    registry.device(peer, Some(identity("phone"))).unwrap();
    registry.device(peer, None).unwrap();
    let reopened = Registry::open(&dir).unwrap();
    assert!(reopened.is_revoked(peer));
    let ticket = reopened
        .invite(address.clone(), identity("pending again"), 60, false)
        .unwrap();
    assert!(!reopened.redeem(peer, &ticket).unwrap());
    assert!(reopened.is_revoked(peer));
    reopened.approve(peer).unwrap();
    assert!(!reopened.is_revoked(peer));
    reopened.device(peer, None).unwrap();
    let ticket = reopened
        .invite(address, identity("automatic consent"), 60, true)
        .unwrap();
    assert!(reopened.redeem(peer, &ticket).unwrap());
    assert!(!Registry::open(&dir).unwrap().is_revoked(peer));
}
