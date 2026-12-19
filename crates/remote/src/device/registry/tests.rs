use super::*;
use crate::{Access, read_key};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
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
fn owner_capacity_rejects_without_consuming_guest_consent() {
    let (_root, dir, registry, address) = setup();
    drop(registry);
    let limits = Limits {
        invitations: 1,
        guests: 1,
    };
    let registry = Registry::open_with_limits(&dir, limits).unwrap();
    assert_eq!(registry.limits(), limits);
    let mut guest = identity("guest");
    guest.grant.session =
        Some(serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"").unwrap());
    guest.grant.expires = Some(u64::MAX);
    let first = registry.share(address.clone(), guest.clone(), 60).unwrap();
    assert!(matches!(
        registry.share(address.clone(), guest.clone(), 60),
        Err(Error::Busy)
    ));
    let peer = SecretKey::generate().public();
    registry.redeem_guest(peer, &first).unwrap();
    let second = registry.share(address, guest, 60).unwrap();
    let next = SecretKey::generate().public();
    assert!(matches!(
        registry.redeem_guest(next, &second),
        Err(Error::Busy)
    ));
    assert!(registry.snapshot().guests.contains_key(&peer));
    registry.revoke_guest(peer).unwrap();
    // Failed admission must retain the one-shot ticket for a later attempt.
    assert!(registry.redeem_guest(next, &second).unwrap());
    let reopened = Registry::open_with_limits(&dir, limits).unwrap();
    assert!(reopened.snapshot().guests.contains_key(&next));
    assert!(matches!(
        reopened.redeem_guest(peer, &second),
        Err(Error::Denied)
    ));
}

#[test]
fn owner_registry_limits_accept_larger_capacity_and_reject_zero() {
    let (_root, dir, _registry, _) = setup();
    let limits = Limits {
        invitations: 1024,
        guests: 256,
    };
    assert_eq!(
        Registry::open_with_limits(&dir, limits).unwrap().limits(),
        limits
    );
    assert!(
        Registry::open_with_limits(
            &dir,
            Limits {
                invitations: 0,
                ..limits
            }
        )
        .is_err()
    );
    assert!(
        Registry::open_with_limits(
            &dir,
            Limits {
                guests: 0,
                ..limits
            }
        )
        .is_err()
    );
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
    let publisher = SecretKey::generate().public();
    registry
        .publisher(publisher, identity("publisher"))
        .unwrap();
    let pending = SecretKey::generate().public();
    let pending_ticket = registry
        .invite(address.clone(), identity("pending"), 60, false)
        .unwrap();
    registry.redeem(pending, &pending_ticket).unwrap();
    let guest = SecretKey::generate().public();
    let mut temporary = identity("guest");
    temporary.grant.session =
        Some(serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"").unwrap());
    temporary.grant.expires = Some(u64::MAX);
    let share = registry.share(address.clone(), temporary, 60).unwrap();
    registry.redeem_guest(guest, &share).unwrap();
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
    assert!(rotated.snapshot().apps.contains_key(&app));
    assert!(rotated.snapshot().publishers.contains_key(&publisher));
    assert!(rotated.snapshot().pending.is_empty());
    assert!(rotated.snapshot().guests.is_empty());
    assert!(!rotated.terminal_grants().contains_key(&guest));
    assert!(matches!(
        rotated.redeem_guest(SecretKey::generate().public(), &share),
        Err(Error::Denied)
    ));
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
    assert!(restored.snapshot().publishers.is_empty());
    assert!(restored.snapshot().guests.is_empty());
    assert!(restored.snapshot().pending.is_empty());
    assert!(restored.is_revoked(approved));
    assert!(restored.is_revoked(revoked_later));
    assert!(restored.is_revoked(SecretKey::generate().public()));
    assert!(
        restored
            .import_tailnet(approved, identity("external reapproval"))
            .is_err()
    );
    assert!(
        restored
            .import_tailnet(
                SecretKey::generate().public(),
                identity("new external peer")
            )
            .is_err()
    );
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

#[test]
fn old_automatic_tickets_cannot_undo_peer_decisions() {
    for deny_pending in [false, true] {
        let (_root, dir, registry, address) = setup();
        let peer = SecretKey::generate().public();
        let other = SecretKey::generate().public();
        let stale = registry
            .invite(address.clone(), identity("old automatic"), 60, true)
            .unwrap();
        let still_stale = registry
            .invite(address.clone(), identity("older automatic"), 60, true)
            .unwrap();
        if deny_pending {
            let pending = registry
                .invite(address.clone(), identity("pending"), 60, false)
                .unwrap();
            registry.redeem(peer, &pending).unwrap();
            registry.deny(peer).unwrap();
        } else {
            registry.device(peer, Some(identity("approved"))).unwrap();
            registry.device(peer, None).unwrap();
        }
        let reopened = Registry::open(&dir).unwrap();
        assert!(matches!(reopened.redeem(peer, &stale), Err(Error::Denied)));
        // A peer's decision does not consume or invalidate a shared invitation.
        assert!(reopened.redeem(other, &stale).unwrap());
        let fresh = reopened
            .invite(address.clone(), identity("new consent"), 60, true)
            .unwrap();
        assert!(reopened.redeem(peer, &fresh).unwrap());
        reopened
            .change(|state| {
                state.snapshot.devices.get_mut(&peer).unwrap().grant.expires = Some(now());
                Ok(())
            })
            .unwrap();
        // Reapproval must not forget the earlier ticket cutoff.
        let reopened = Registry::open(&dir).unwrap();
        assert!(matches!(
            reopened.redeem(peer, &still_stale),
            Err(Error::Denied)
        ));
        let fresh = reopened
            .invite(address, identity("manual consent"), 60, false)
            .unwrap();
        assert!(!reopened.redeem(peer, &fresh).unwrap());
        reopened.approve(peer).unwrap();
        assert_eq!(reopened.snapshot().devices[&peer].name, "manual consent");
    }
}

#[test]
fn expired_grants_and_pending_requests_allow_fresh_tickets() {
    for (pending, automatic) in [(false, false), (false, true), (true, false), (true, true)] {
        let (_root, dir, registry, address) = setup();
        let peer = SecretKey::generate().public();
        let previous = registry
            .invite(address.clone(), identity("old"), 60, !pending)
            .unwrap();
        registry.redeem(peer, &previous).unwrap();
        registry
            .change(|state| {
                let identities = if pending {
                    &mut state.snapshot.pending
                } else {
                    &mut state.snapshot.devices
                };
                identities.get_mut(&peer).unwrap().grant.expires = Some(now());
                Ok(())
            })
            .unwrap();
        let reopened = Registry::open(&dir).unwrap();
        let fresh = reopened
            .invite(address, identity("replacement"), 60, automatic)
            .unwrap();
        assert_eq!(reopened.redeem(peer, &fresh).unwrap(), automatic);
        if !automatic {
            reopened.approve(peer).unwrap();
        }
        assert!(!reopened.snapshot().pending.contains_key(&peer));
        assert_eq!(reopened.snapshot().devices[&peer].name, "replacement");
    }
}

#[test]
fn expired_guests_allow_fresh_guest_or_enrollment_consent() {
    for enrollment in [None, Some(false), Some(true)] {
        let (_root, dir, registry, address) = setup();
        let peer = SecretKey::from_bytes(&[31; 32]).public();
        let mut old = identity("old guest");
        old.grant.session =
            Some(serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"").unwrap());
        old.grant.expires = Some(u64::MAX);
        old.grant.access.write = true;
        let previous = registry.share(address.clone(), old.clone(), 60).unwrap();
        registry.redeem_guest(peer, &previous).unwrap();
        registry.request_guest_control(peer).unwrap();
        registry.guest_control(peer, true).unwrap();
        let mut replacement = old;
        replacement.name = "fresh consent".into();
        let fresh = match enrollment {
            None => registry.share(address, replacement.clone(), 60),
            Some(automatic) => registry.invite(address, replacement.clone(), 60, automatic),
        }
        .unwrap();
        // Current consent cannot be replaced, and rejection preserves the ticket.
        assert!(matches!(registry.redeem(peer, &fresh), Err(Error::Denied)));
        assert!(
            registry.snapshot().guests[&peer]
                .identity
                .grant
                .access
                .write
        );
        registry
            .change(|state| {
                state
                    .snapshot
                    .guests
                    .get_mut(&peer)
                    .unwrap()
                    .identity
                    .grant
                    .expires = Some(0);
                Ok(())
            })
            .unwrap();
        let reopened = Registry::open(&dir).unwrap();
        assert!(reopened.request_guest_control(peer).is_err());
        if enrollment.is_some() {
            // The guest-only entry point must not consume enrollment consent.
            assert!(matches!(
                reopened.redeem_guest(peer, &fresh),
                Err(Error::Denied)
            ));
            assert_eq!(reopened.snapshot().guests[&peer].identity.name, "old guest");
        }
        assert_eq!(
            reopened.redeem(peer, &fresh).unwrap(),
            enrollment != Some(false)
        );
        let committed = Registry::open(&dir).unwrap();
        let snapshot = committed.snapshot();
        match enrollment {
            None => {
                let guest = &snapshot.guests[&peer];
                assert_eq!(guest.identity.name, replacement.name);
                assert!(!guest.identity.grant.access.write);
                assert!(guest.control_allowed);
                assert!(!guest.control_requested);
                assert!(!snapshot.devices.contains_key(&peer));
                assert!(!snapshot.pending.contains_key(&peer));
            }
            Some(automatic) => {
                assert!(!snapshot.guests.contains_key(&peer));
                assert_eq!(snapshot.devices.contains_key(&peer), automatic);
                assert_eq!(snapshot.pending.contains_key(&peer), !automatic);
                if !automatic {
                    committed.approve(peer).unwrap();
                }
                assert_eq!(committed.snapshot().devices[&peer].grant, replacement.grant);
            }
        }
        assert!(matches!(
            committed.redeem(SecretKey::from_bytes(&[32; 32]).public(), &fresh),
            Err(Error::Denied)
        ));
    }
}

#[test]
fn expired_guest_renewal_preserves_revocation_ticket_cutoff() {
    let (_root, dir, registry, address) = setup();
    let peer = SecretKey::from_bytes(&[33; 32]).public();
    let mut guest = identity("guest");
    guest.grant.session =
        Some(serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"").unwrap());
    guest.grant.expires = Some(u64::MAX);
    let stale_guest = registry.share(address.clone(), guest.clone(), 60).unwrap();
    let stale_enrollment = registry
        .invite(address.clone(), identity("stale enrollment"), 60, true)
        .unwrap();
    let first = registry.share(address.clone(), guest.clone(), 60).unwrap();
    registry.redeem_guest(peer, &first).unwrap();
    registry.revoke_guest(peer).unwrap();
    assert!(matches!(
        registry.redeem_guest(peer, &stale_guest),
        Err(Error::Denied)
    ));
    let fresh = registry.share(address.clone(), guest, 60).unwrap();
    registry.redeem_guest(peer, &fresh).unwrap();
    registry
        .change(|state| {
            state
                .snapshot
                .guests
                .get_mut(&peer)
                .unwrap()
                .identity
                .grant
                .expires = Some(0);
            Ok(())
        })
        .unwrap();
    let reopened = Registry::open(&dir).unwrap();
    for ticket in [&stale_guest, &stale_enrollment] {
        assert!(matches!(reopened.redeem(peer, ticket), Err(Error::Denied)));
    }
    assert!(reopened.snapshot().guests.contains_key(&peer));
    let fresh = reopened
        .invite(address, identity("fresh enrollment"), 60, true)
        .unwrap();
    reopened.redeem(peer, &fresh).unwrap();
    let snapshot = Registry::open(&dir).unwrap().snapshot();
    assert!(!snapshot.guests.contains_key(&peer));
    assert_eq!(snapshot.devices[&peer].name, "fresh enrollment");
}

#[test]
fn legacy_upgrade_keeps_revocations_and_treats_unknown_sources_as_local() {
    let (_root, dir, registry, address) = setup();
    let revoked = SecretKey::generate().public();
    let local = SecretKey::generate().public();
    let other = SecretKey::generate().public();
    registry.device(revoked, None).unwrap();
    registry
        .device(local, Some(identity("legacy device")))
        .unwrap();
    let automatic = registry
        .invite(address.clone(), identity("legacy automatic"), 60, true)
        .unwrap();
    let manual = registry
        .invite(address, identity("legacy manual"), 60, false)
        .unwrap();
    // Version 1 cannot distinguish tickets minted before and after revocation.
    let mut legacy = serde_json::to_value(&*registry.state.lock().unwrap()).unwrap();
    let object = legacy.as_object_mut().unwrap();
    object.insert("version".into(), 1.into());
    for field in ["generation", "invalidated", "tailnet"] {
        object.remove(field);
    }
    for invitation in object
        .get_mut("invitations")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        invitation.as_object_mut().unwrap().remove("generation");
    }
    fs::write(
        dir.join("registry.json"),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();
    let upgraded = Registry::open(&dir).unwrap();
    assert!(matches!(
        upgraded.redeem(revoked, &automatic),
        Err(Error::Denied)
    ));
    assert!(upgraded.redeem(other, &automatic).unwrap());
    upgraded
        .change(|state| {
            state
                .snapshot
                .devices
                .get_mut(&local)
                .unwrap()
                .grant
                .expires = Some(now());
            Ok(())
        })
        .unwrap();
    let upgraded = Registry::open(&dir).unwrap();
    assert!(
        upgraded
            .import_tailnet(local, identity("external"))
            .is_err()
    );
    assert!(!upgraded.redeem(revoked, &manual).unwrap());
    upgraded.approve(revoked).unwrap();
    assert!(!Registry::open(&dir).unwrap().is_revoked(revoked));
}

#[test]
fn tailnet_renewal_requires_expired_tailnet_provenance() {
    let (_root, dir, registry, _address) = setup();
    let peer = SecretKey::generate().public();
    registry
        .import_tailnet(peer, identity("first import"))
        .unwrap();
    assert!(
        registry
            .import_tailnet(peer, identity("duplicate"))
            .is_err()
    );
    registry
        .change(|state| {
            state.snapshot.devices.get_mut(&peer).unwrap().grant.expires = Some(now());
            Ok(())
        })
        .unwrap();
    let reopened = Registry::open(&dir).unwrap();
    reopened.import_tailnet(peer, identity("renewed")).unwrap();
    assert_eq!(reopened.snapshot().devices[&peer].name, "renewed");
    // A local edit takes ownership even if the external import used the same name.
    reopened
        .device(peer, Some(identity("local policy")))
        .unwrap();
    reopened
        .change(|state| {
            state.snapshot.devices.get_mut(&peer).unwrap().grant.expires = Some(now());
            Ok(())
        })
        .unwrap();
    let reopened = Registry::open(&dir).unwrap();
    assert!(reopened.import_tailnet(peer, identity("external")).is_err());
    reopened.device(peer, None).unwrap();
    assert!(
        Registry::open(&dir)
            .unwrap()
            .import_tailnet(peer, identity("external"))
            .is_err()
    );
}

#[test]
fn tailnet_import_cannot_override_pending_apps_or_local_identities() {
    let (_root, dir, registry, address) = setup();
    let pending = SecretKey::generate().public();
    let app = SecretKey::generate().public();
    let ticket = registry
        .invite(address.clone(), identity("pending"), 60, false)
        .unwrap();
    registry.redeem(pending, &ticket).unwrap();
    registry.app(app, Some(identity("app"))).unwrap();
    registry
        .change(|state| {
            state
                .snapshot
                .pending
                .get_mut(&pending)
                .unwrap()
                .grant
                .expires = Some(now());
            state.snapshot.apps.get_mut(&app).unwrap().grant.expires = Some(now());
            Ok(())
        })
        .unwrap();
    for peer in [
        pending,
        app,
        address.id,
        read_key(&dir.join("owner.key")).unwrap().public(),
    ] {
        assert!(registry.import_tailnet(peer, identity("external")).is_err());
    }
    registry.deny(pending).unwrap();
    assert!(
        registry
            .import_tailnet(pending, identity("external"))
            .is_err()
    );
}

#[test]
fn incomplete_current_revocation_state_is_rejected() {
    let (_root, dir, registry, _address) = setup();
    registry
        .device(SecretKey::generate().public(), None)
        .unwrap();
    let mut incomplete = serde_json::to_value(&*registry.state.lock().unwrap()).unwrap();
    incomplete.as_object_mut().unwrap().remove("invalidated");
    fs::write(
        dir.join("registry.json"),
        serde_json::to_vec(&incomplete).unwrap(),
    )
    .unwrap();
    assert!(Registry::open(&dir).is_err());
}

#[test]
fn guest_capacity_preserves_unconsumed_tickets_and_repeated_requests_do_not_write() {
    let (_root, dir, registry, address) = setup();
    let mut guest = identity("guest");
    guest.grant.session =
        Some(serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"").unwrap());
    guest.grant.expires = Some(u64::MAX);
    guest.grant.access.write = true;
    let mut peers = Vec::new();
    for byte in 1..=32 {
        let peer = SecretKey::from_bytes(&[byte; 32]).public();
        let ticket = registry.share(address.clone(), guest.clone(), 60).unwrap();
        registry.redeem_guest(peer, &ticket).unwrap();
        peers.push(peer);
    }
    registry.request_guest_control(peers[0]).unwrap();
    let inode = fs::metadata(dir.join("registry.json")).unwrap().ino();
    registry.request_guest_control(peers[0]).unwrap();
    assert_eq!(
        fs::metadata(dir.join("registry.json")).unwrap().ino(),
        inode
    );

    let waiting = SecretKey::from_bytes(&[33; 32]).public();
    let ticket = registry.share(address, guest, 60).unwrap();
    assert!(matches!(
        registry.redeem_guest(waiting, &ticket),
        Err(Error::Busy)
    ));
    registry.revoke_guest(peers[0]).unwrap();
    assert!(registry.redeem_guest(waiting, &ticket).unwrap());
    let reopened = Registry::open(&dir).unwrap();
    assert!(reopened.terminal_grants().contains_key(&waiting));
    assert!(!reopened.terminal_grants().contains_key(&peers[0]));
    assert!(reopened.request_guest_control(peers[0]).is_err());

    registry
        .change(|state| {
            state
                .snapshot
                .guests
                .get_mut(&peers[1])
                .unwrap()
                .identity
                .grant
                .expires = Some(0);
            Ok(())
        })
        .unwrap();
    let replacement = SecretKey::from_bytes(&[34; 32]).public();
    let ticket = registry
        .share(
            EndpointAddr::new(read_key(&dir.join("device.key")).unwrap().public()),
            reopened.snapshot().guests[&waiting].identity.clone(),
            60,
        )
        .unwrap();
    assert!(registry.redeem_guest(replacement, &ticket).unwrap());
    let snapshot = Registry::open(&dir).unwrap().snapshot();
    assert!(snapshot.guests.contains_key(&replacement));
    assert!(!snapshot.guests.contains_key(&peers[1]));
}

#[test]
fn registry_rejects_linked_and_malformed_key_files() {
    let (root, dir, _registry, _address) = setup();
    let key = dir.join("device.key");
    let linked = root.path().join("linked-key");
    fs::hard_link(&key, &linked).unwrap();
    assert!(Registry::open(&dir).is_err());
    fs::remove_file(&linked).unwrap();
    let bytes = fs::read(&key).unwrap();
    fs::write(&key, &bytes[..31]).unwrap();
    assert!(Registry::open(&dir).is_err());
    fs::write(&key, bytes).unwrap();
    fs::rename(&key, &linked).unwrap();
    symlink(&linked, &key).unwrap();
    assert!(Registry::open(&dir).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn interrupted_registry_write_preserves_consent_and_allows_offline_recovery() {
    use std::{os::unix::process::ExitStatusExt, process::Command};

    const CHILD: &str = "TERMINAL_ENGINE_REGISTRY_CRASH";
    if let Some(directory) = std::env::var_os(CHILD) {
        let directory = PathBuf::from(directory);
        let _guard = crate::device::lock(&directory).unwrap();
        let registry = Registry::open(&directory).unwrap();
        // RLIMIT_FSIZE terminates this process during the actual buffered write.
        registry
            .device(
                SecretKey::from_bytes(&[99; 32]).public(),
                Some(identity(&"x".repeat(64 * 1024))),
            )
            .unwrap();
        panic!("the file-size limit did not interrupt storage");
    }

    let (root, dir, registry, address) = setup();
    let approved = SecretKey::from_bytes(&[97; 32]).public();
    let revoked = SecretKey::from_bytes(&[98; 32]).public();
    let ticket = registry
        .invite(address.clone(), identity("approved"), 60, true)
        .unwrap();
    registry.redeem(approved, &ticket).unwrap();
    registry.device(revoked, None).unwrap();
    let committed = fs::read(dir.join("registry.json")).unwrap();
    drop(registry);
    let status = Command::new("/bin/sh")
        .args(["-c", "ulimit -c 0; ulimit -f 1; exec \"$@\"", "registry-crash"])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "device::registry::tests::interrupted_registry_write_preserves_consent_and_allows_offline_recovery",
            "--nocapture",
        ])
        .env(CHILD, &dir)
        .status()
        .unwrap();
    assert!(status.signal().is_some(), "{status}");
    let _guard = crate::device::lock(&dir).unwrap();
    assert_eq!(fs::read(dir.join("registry.json")).unwrap(), committed);
    let reopened = Registry::open(&dir).unwrap();
    assert!(reopened.terminal_grant(approved).is_ok());
    assert!(reopened.terminal_grant(revoked).is_err());
    assert!(matches!(
        reopened.redeem(SecretKey::generate().public(), &ticket),
        Err(Error::Denied)
    ));
    let backup = root.path().join("before-rotation");
    assert_ne!(rotate(&dir, &backup).unwrap(), address.id);
    assert_eq!(recover(&dir, &backup).unwrap(), address.id);
    let restored = Registry::open(&dir).unwrap();
    assert!(restored.terminal_grants().is_empty());
    assert!(restored.is_revoked(approved));
    assert!(restored.is_revoked(revoked));
}

#[test]
fn enrollment_report_distinguishes_revocation_pending_consent_and_expiry() {
    use crate::device::EnrollmentState;
    let (_root, _dir, registry, address) = setup();
    let peer = SecretKey::generate().public();
    registry.device(peer, None).unwrap();
    assert!(matches!(
        registry.enrollment().unwrap()[&peer],
        EnrollmentState::Revoked
    ));
    let ticket = registry
        .invite(address, identity("new consent"), 60, false)
        .unwrap();
    assert!(!registry.redeem(peer, &ticket).unwrap());
    assert!(matches!(
        registry.enrollment().unwrap()[&peer],
        EnrollmentState::Pending(_)
    ));
    assert!(registry.terminal_grant(peer).is_err());
    registry.approve(peer).unwrap();
    assert!(matches!(
        registry.enrollment().unwrap()[&peer],
        EnrollmentState::Approved(_)
    ));
    registry
        .state
        .lock()
        .unwrap()
        .snapshot
        .devices
        .get_mut(&peer)
        .unwrap()
        .grant
        .expires = Some(0);
    assert!(matches!(
        registry.enrollment().unwrap()[&peer],
        EnrollmentState::Expired(_)
    ));
    assert!(registry.terminal_grant(peer).is_err());
}
