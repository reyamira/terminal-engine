use super::*;
use crate::device::{Grant, Identity, registry::Registry};

#[test]
fn missing_persisted_scopes_and_current_enrollment_fields_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("device");
    initialize(&dir).unwrap();
    let mut state = load(&dir).unwrap();
    let peer = SecretKey::generate().public();
    state.snapshot.devices.insert(
        peer,
        Identity {
            name: "scoped".into(),
            grant: Grant {
                access: crate::Access::READ_ONLY,
                session: Some(
                    serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap(),
                ),
                expires: Some(crate::device::now() + 60),
            },
        },
    );
    save(&dir, &state).unwrap();
    let original = serde_json::to_value(&state).unwrap();
    for version in [1, VERSION] {
        for field in ["session", "expires"] {
            let mut value = original.clone();
            value["version"] = version.into();
            value["snapshot"]["devices"][peer.to_string()]["grant"]
                .as_object_mut()
                .unwrap()
                .remove(field);
            write_invalid(&dir, &value);
        }
    }
    for field in [
        "revoked",
        "require_explicit_approval",
        "generation",
        "invalidated",
        "tailnet",
    ] {
        let mut value = original.clone();
        value.as_object_mut().unwrap().remove(field);
        write_invalid(&dir, &value);
    }
    let mut value = original.clone();
    value["version"] = (VERSION + 1).into();
    write_invalid(&dir, &value);
    value = original;
    value["snapshot"]["devices"][peer.to_string()]["grant"]["future_scope"] = true.into();
    write_invalid(&dir, &value);
}

fn write_invalid(dir: &Path, value: &serde_json::Value) {
    let bytes = serde_json::to_vec(value).unwrap();
    fs::write(dir.join(STATE), &bytes).unwrap();
    assert!(Registry::open(dir).is_err());
    assert_eq!(fs::read(dir.join(STATE)).unwrap(), bytes);
}

#[test]
fn duplicate_authorization_fields_are_not_collapsed_during_format_validation() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("device");
    initialize(&dir).unwrap();
    let state = fs::read_to_string(dir.join(STATE)).unwrap();
    let duplicate = state.replacen("{", "{\"require_explicit_approval\":true,", 1);
    fs::write(dir.join(STATE), duplicate.as_bytes()).unwrap();
    assert!(Registry::open(&dir).is_err());
}

#[test]
fn duplicate_identity_maps_cannot_replace_grants_or_ticket_cutoffs() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("device");
    initialize(&dir).unwrap();
    let mut state = load(&dir).unwrap();
    let peer = SecretKey::generate().public();
    state.invalidated.insert(peer, 2);
    state.generation = 2;
    state.revoked.insert(peer);
    save(&dir, &state).unwrap();
    let original = fs::read_to_string(dir.join(STATE)).unwrap();
    let id = serde_json::to_string(&peer).unwrap();
    let duplicate = original.replace(
        &format!("\"invalidated\":{{{id}:2}}"),
        &format!("\"invalidated\":{{{id}:2,{id}:1}}"),
    );
    assert_ne!(duplicate, original);
    fs::write(dir.join(STATE), &duplicate).unwrap();
    assert!(Registry::open(&dir).is_err());
    assert_eq!(fs::read_to_string(dir.join(STATE)).unwrap(), duplicate);
}

#[test]
fn current_invitation_scope_is_required_without_changing_written_or_legacy_data() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("device");
    initialize(&dir).unwrap();
    let registry = Registry::open(&dir).unwrap();
    let address = crate::EndpointAddr::new(load(&dir).unwrap().device);
    let grant = Grant {
        access: crate::Access::READ_ONLY,
        session: Some(serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap()),
        expires: Some(crate::device::now() + 60),
    };
    let ticket = registry
        .share(
            address,
            Identity {
                name: "guest".into(),
                grant,
            },
            60,
        )
        .unwrap();
    let original = serde_json::to_value(load(&dir).unwrap()).unwrap();
    // Current 0.9 writers include both fields and remain readable after reopening.
    let reopened = Registry::open(&dir).unwrap();
    assert!(
        reopened
            .redeem_guest(SecretKey::generate().public(), &ticket)
            .unwrap()
    );
    let mut nonautomatic = original.clone();
    nonautomatic["invitations"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .next()
        .unwrap()["automatic"] = false.into();
    write_invalid(&dir, &nonautomatic);
    for field in ["generation", "guest"] {
        let mut value = original.clone();
        value["invitations"]
            .as_object_mut()
            .unwrap()
            .values_mut()
            .next()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(field);
        write_invalid(&dir, &value);
    }
    let mut legacy = original;
    legacy["version"] = 1.into();
    for invitation in legacy["invitations"].as_object_mut().unwrap().values_mut() {
        let fields = invitation.as_object_mut().unwrap();
        fields.remove("generation");
        fields.remove("guest");
    }
    fs::write(dir.join(STATE), serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(Registry::open(&dir).is_ok());
}

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
#[test]
fn uncertain_directory_publication_preserves_both_complete_generations() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("device");
    initialize(&dir).unwrap();
    let old = load(&dir).unwrap();
    let temporary = stage(&dir).unwrap();
    let retained = temporary.path().to_path_buf();
    let device = SecretKey::generate();
    let owner = fresh_owner(&device);
    let state = State::new(device.public(), owner.public());
    populate(temporary.path(), &device, &owner, &state).unwrap();
    assert!(matches!(
        publish_with_sync(temporary, &dir, true, |_| {
            Err(std::io::Error::from_raw_os_error(5))
        }),
        Err(Error::Uncertain(_))
    ));
    assert_eq!(load(&dir).unwrap().device, device.public());
    assert_eq!(load(&retained).unwrap().device, old.device);
    // Either complete generation can be selected explicitly after an uncertain
    // filesystem commit. Recovery still replaces the owner and all inbound grants.
    assert_eq!(recover(&dir, &retained).unwrap(), old.device);
    let restored = load(&dir).unwrap();
    assert_ne!(restored.owner, old.owner);
    assert!(restored.require_explicit_approval);
    assert!(restored.snapshot.devices.is_empty());
}

#[test]
fn failed_registry_replacement_does_not_publish_new_authority() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("device");
    initialize(&dir).unwrap();
    let registry = Registry::open(&dir).unwrap();
    let original = fs::read(dir.join(STATE)).unwrap();
    fs::remove_file(dir.join(STATE)).unwrap();
    fs::create_dir(dir.join(STATE)).unwrap();
    let peer = SecretKey::generate().public();
    let result = registry.device(
        peer,
        Some(Identity {
            name: "uncommitted".into(),
            grant: Grant {
                access: crate::Access::READ_ONLY,
                session: None,
                expires: None,
            },
        }),
    );
    assert!(result.is_err());
    assert!(!registry.snapshot().devices.contains_key(&peer));
    assert!(registry.terminal_grant(peer).is_err());
    fs::remove_dir(dir.join(STATE)).unwrap();
    write_file(&dir.join(STATE), &original).unwrap();
    assert!(Registry::open(&dir).unwrap().terminal_grant(peer).is_err());
}
