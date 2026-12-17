use super::*;
use crate::{Error, SecretKey, Uuid};

fn owner(byte: u8) -> EndpointId {
    SecretKey::from_bytes(&[byte; 32]).public()
}

fn member(byte: u8) -> Member {
    Member {
        reference: SessionRef {
            owner: owner(byte),
            session: serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap(),
        },
        relationship: Relationship::Published,
        metadata: BTreeMap::new(),
    }
}

fn metadata(values: &[(&str, &str)]) -> BTreeMap<String, String> {
    values
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn pair() -> (tempfile::TempDir, Store, Store) {
    let directory = tempfile::tempdir().unwrap();
    let first = Store::open(&directory.path().join("first"), Limits::default()).unwrap();
    let second = Store::open(&directory.path().join("second"), Limits::default()).unwrap();
    (directory, first, second)
}

fn seed(first: &Store, second: &mut Store, id: WorkspaceId) -> Snapshot {
    let snapshot = first.export_workspace(id).unwrap();
    let bytes = snapshot.to_bytes(Limits::default()).unwrap();
    let imported = Snapshot::from_bytes(&bytes, Limits::default()).unwrap();
    assert_eq!(
        second
            .import_workspace(&Snapshot::absent(id), &imported, owner(2))
            .unwrap(),
        Reconcile::Applied
    );
    assert_eq!(second.export_workspace(id).unwrap(), snapshot);
    snapshot
}

#[test]
fn offline_round_trip_merges_metadata_members_and_rebases_relationships() {
    let (directory, mut first, mut second) = pair();
    let unrelated = second.create("private").unwrap();
    let unrelated_before = second.export_workspace(unrelated).unwrap();
    let id = first.create("shared").unwrap();
    let first_member = member(1);
    let second_member = member(2);
    first.put_member(id, first_member.clone()).unwrap();
    first.put_member(id, second_member.clone()).unwrap();
    first
        .set_metadata(id, metadata(&[("remove", "old")]))
        .unwrap();
    let base = seed(&first, &mut second, id);
    let bytes = base.to_bytes(Limits::default()).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(!text.contains("relationship"));
    assert_eq!(
        second
            .get(id)
            .unwrap()
            .members
            .iter()
            .find(|m| m.reference == first_member.reference)
            .unwrap()
            .relationship,
        Relationship::Remote
    );
    assert_eq!(
        second
            .get(id)
            .unwrap()
            .members
            .iter()
            .find(|m| m.reference == second_member.reference)
            .unwrap()
            .relationship,
        Relationship::Local
    );

    first.rename(id, "renamed").unwrap();
    first
        .set_metadata(id, metadata(&[("left", "one")]))
        .unwrap();
    let mut changed_first = first_member.clone();
    changed_first.metadata = metadata(&[("left", "one")]);
    first.put_member(id, changed_first).unwrap();
    let added_first = member(3);
    first.put_member(id, added_first.clone()).unwrap();
    second.set_lifecycle(id, Lifecycle::Archived).unwrap();
    second
        .set_metadata(id, metadata(&[("remove", "old"), ("right", "two")]))
        .unwrap();
    let mut changed_second = first_member.clone();
    changed_second.metadata = metadata(&[("right", "two")]);
    second.put_member(id, changed_second).unwrap();
    second.remove_member(id, second_member.reference).unwrap();
    let added_second = member(4);
    second.put_member(id, added_second.clone()).unwrap();

    let left = first.export_workspace(id).unwrap();
    let right = second.export_workspace(id).unwrap();
    assert_eq!(
        first.import_workspace(&base, &right, owner(1)).unwrap(),
        Reconcile::Applied
    );
    assert_eq!(
        second.import_workspace(&base, &left, owner(2)).unwrap(),
        Reconcile::Applied
    );
    let merged = first.export_workspace(id).unwrap();
    assert_eq!(second.export_workspace(id).unwrap(), merged);
    assert_eq!(
        second.export_workspace(unrelated).unwrap(),
        unrelated_before
    );
    let workspace = first.get(id).unwrap();
    assert_eq!(workspace.name(), "renamed");
    assert_eq!(workspace.lifecycle(), Lifecycle::Archived);
    assert_eq!(
        workspace.metadata(),
        &metadata(&[("left", "one"), ("right", "two")])
    );
    assert_eq!(workspace.members().len(), 3);
    let merged_member = workspace
        .members
        .iter()
        .find(|m| m.reference == first_member.reference)
        .unwrap();
    assert_eq!(
        merged_member.metadata,
        metadata(&[("left", "one"), ("right", "two")])
    );
    assert_eq!(merged_member.relationship, Relationship::Published);
    assert_eq!(
        workspace
            .members
            .iter()
            .find(|m| m.reference == added_second.reference)
            .unwrap()
            .relationship,
        Relationship::Remote
    );
    drop(second);
    let second = Store::open(&directory.path().join("second"), Limits::default()).unwrap();
    assert_eq!(second.export_workspace(id).unwrap(), merged);
}

#[test]
fn offline_stale_replay_and_explicit_deletion_do_not_resurrect_data() {
    let (_directory, mut first, mut second) = pair();
    let id = first.create("shared").unwrap();
    let base = seed(&first, &mut second, id);
    first.rename(id, "new").unwrap();
    let revision = first.revision();
    assert_eq!(
        first.import_workspace(&base, &base, owner(1)).unwrap(),
        Reconcile::Unchanged
    );
    assert_eq!(first.revision(), revision);
    assert_eq!(first.get(id).unwrap().name(), "new");
    let changed = first.export_workspace(id).unwrap();
    assert_eq!(
        second.import_workspace(&base, &changed, owner(2)).unwrap(),
        Reconcile::Applied
    );
    let revision = second.revision();
    assert_eq!(
        second.import_workspace(&base, &changed, owner(2)).unwrap(),
        Reconcile::Unchanged
    );
    assert_eq!(second.revision(), revision);
    second.rename(id, "newer").unwrap();
    assert_eq!(
        second.import_workspace(&base, &changed, owner(2)).unwrap(),
        Reconcile::Conflicts(vec![Conflict::Name])
    );
    assert_eq!(second.get(id).unwrap().name(), "newer");

    first.delete(id).unwrap();
    let deleted = first.export_workspace(id).unwrap();
    assert!(deleted.is_absent());
    assert_eq!(
        first
            .import_workspace(&changed, &changed, owner(1))
            .unwrap(),
        Reconcile::Unchanged
    );
    assert!(first.get(id).is_none());
    assert_eq!(
        second
            .import_workspace(&changed, &deleted, owner(2))
            .unwrap(),
        Reconcile::Conflicts(vec![Conflict::Deletion])
    );
    // After an explicit resolution, deletion can be accepted against an agreed baseline.
    second.rename(id, "new").unwrap();
    assert_eq!(
        second
            .import_workspace(&changed, &deleted, owner(2))
            .unwrap(),
        Reconcile::Applied
    );
    assert!(second.get(id).is_none());
    let revision = second.revision();
    assert_eq!(
        second
            .import_workspace(&changed, &deleted, owner(2))
            .unwrap(),
        Reconcile::Unchanged
    );
    assert_eq!(second.revision(), revision);
}

#[test]
fn offline_conflicts_preserve_all_fields_and_revision() {
    let (_directory, mut first, mut second) = pair();
    let id = first.create("shared").unwrap();
    let mut original = member(1);
    original.metadata = metadata(&[("role", "old")]);
    first.put_member(id, original.clone()).unwrap();
    first.set_metadata(id, metadata(&[("key", "old")])).unwrap();
    let base = seed(&first, &mut second, id);
    first.rename(id, "left").unwrap();
    second.rename(id, "right").unwrap();
    first
        .set_metadata(id, metadata(&[("key", "left")]))
        .unwrap();
    second
        .set_metadata(id, metadata(&[("key", "right"), ("independent", "yes")]))
        .unwrap();
    first.remove_member(id, original.reference).unwrap();
    original.metadata = metadata(&[("role", "new")]);
    second.put_member(id, original.clone()).unwrap();
    let before = first.export_workspace(id).unwrap();
    let revision = first.revision();
    let incoming = second.export_workspace(id).unwrap();
    assert_eq!(
        first.import_workspace(&base, &incoming, owner(1)).unwrap(),
        Reconcile::Conflicts(vec![
            Conflict::Name,
            Conflict::Metadata("key".into()),
            Conflict::Member(original.reference)
        ])
    );
    assert_eq!(first.export_workspace(id).unwrap(), before);
    assert_eq!(first.revision(), revision);
    first.delete(id).unwrap();
    assert_eq!(
        first.import_workspace(&base, &incoming, owner(1)).unwrap(),
        Reconcile::Conflicts(vec![Conflict::Deletion])
    );
    assert!(first.get(id).is_none());
}

#[test]
fn offline_limits_and_catalog_collisions_are_atomic() {
    let (_directory, mut first, mut second) = pair();
    let id = first.create("shared").unwrap();
    first.set_metadata(id, metadata(&[("a", "1")])).unwrap();
    let base = seed(&first, &mut second, id);
    first
        .set_metadata(id, metadata(&[("a", "1"), ("b", "2")]))
        .unwrap();
    second
        .set_metadata(id, metadata(&[("a", "1"), ("c", "3")]))
        .unwrap();
    second.limits.max_metadata_bytes_per_workspace = 4;
    let before = second.export_workspace(id).unwrap();
    let revision = second.revision();
    let incoming = first.export_workspace(id).unwrap();
    assert!(second.import_workspace(&base, &incoming, owner(2)).is_err());
    assert_eq!(second.export_workspace(id).unwrap(), before);
    assert_eq!(second.revision(), revision);
    second.limits = Limits::default();
    first.rename(id, "collision").unwrap();
    let unrelated = second.create("collision").unwrap();
    let incoming = first.export_workspace(id).unwrap();
    let revision = second.revision();
    assert!(second.import_workspace(&base, &incoming, owner(2)).is_err());
    assert_eq!(second.export_workspace(id).unwrap(), before);
    assert_eq!(second.named("collision").unwrap().id(), unrelated);
    assert_eq!(second.revision(), revision);
    let wrong_base = Snapshot::absent(unrelated);
    assert!(
        second
            .import_workspace(&wrong_base, &incoming, owner(2))
            .is_err()
    );

    let bytes = incoming.to_bytes(Limits::default()).unwrap();
    let mut limits = Limits::default();
    limits.max_file_bytes = bytes.len() as u64 - 1;
    assert!(Snapshot::from_bytes(&bytes, limits).is_err());
    assert!(incoming.to_bytes(limits).is_err());
    second.rename(unrelated, "private").unwrap();
    let revision = second.revision();
    second.limits.max_file_bytes = bytes.len() as u64;
    assert!(matches!(
        second.import_workspace(&base, &incoming, owner(2)),
        Err(Error::Invalid(message)) if message.contains("file budget exceeded")
    ));
    assert_eq!(second.revision(), revision);
    assert_eq!(second.export_workspace(id).unwrap(), before);

    let mut invalid: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    invalid["route"] = serde_json::json!("127.0.0.1:9999");
    assert!(
        Snapshot::from_bytes(&serde_json::to_vec(&invalid).unwrap(), Limits::default()).is_err()
    );
    invalid.as_object_mut().unwrap().remove("route");
    invalid["version"] = serde_json::json!(2);
    assert!(
        Snapshot::from_bytes(&serde_json::to_vec(&invalid).unwrap(), Limits::default()).is_err()
    );
    invalid["version"] = serde_json::json!(1);
    invalid["workspace"]["members"] = serde_json::to_value(vec![member(1)]).unwrap();
    assert!(
        Snapshot::from_bytes(&serde_json::to_vec(&invalid).unwrap(), Limits::default()).is_err()
    );
}

#[test]
fn offline_member_and_workspace_budgets_reject_first_import() {
    let (_directory, mut first, mut second) = pair();
    let id = first.create("shared").unwrap();
    first.put_member(id, member(1)).unwrap();
    first.put_member(id, member(2)).unwrap();
    let incoming = first.export_workspace(id).unwrap();
    second.limits.max_members_per_workspace = 1;
    let revision = second.revision();
    assert!(
        second
            .import_workspace(&Snapshot::absent(id), &incoming, owner(2))
            .is_err()
    );
    assert!(second.get(id).is_none());
    assert_eq!(second.revision(), revision);
    let bytes = incoming.to_bytes(Limits::default()).unwrap();
    assert!(Snapshot::from_bytes(&bytes, second.limits).is_err());
    second.limits = Limits::default();
    second.limits.max_workspaces = 1;
    second.create("private").unwrap();
    assert!(
        second
            .import_workspace(&Snapshot::absent(id), &incoming, owner(2))
            .is_err()
    );
    assert!(second.get(id).is_none());
    assert_eq!(second.workspaces().len(), 1);

    let mut invalid: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let duplicate = invalid["workspace"]["members"][0].clone();
    invalid["workspace"]["members"][1] = duplicate;
    assert!(matches!(
        Snapshot::from_bytes(&serde_json::to_vec(&invalid).unwrap(), Limits::default()),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn offline_metadata_removal_conflicts_with_concurrent_member_edit() {
    let (_directory, mut first, mut second) = pair();
    let id = first.create("shared").unwrap();
    let mut original = member(1);
    original.metadata = metadata(&[("role", "old")]);
    first.put_member(id, original.clone()).unwrap();
    first
        .set_metadata(id, metadata(&[("label", "old")]))
        .unwrap();
    let base = seed(&first, &mut second, id);
    first.set_metadata(id, BTreeMap::new()).unwrap();
    original.metadata.clear();
    first.put_member(id, original.clone()).unwrap();
    second
        .set_metadata(id, metadata(&[("label", "new")]))
        .unwrap();
    original.metadata = metadata(&[("role", "new")]);
    second.put_member(id, original.clone()).unwrap();
    let incoming = second.export_workspace(id).unwrap();
    let before = first.export_workspace(id).unwrap();
    let revision = first.revision();
    assert_eq!(
        first.import_workspace(&base, &incoming, owner(1)).unwrap(),
        Reconcile::Conflicts(vec![
            Conflict::Metadata("label".into()),
            Conflict::MemberMetadata {
                reference: original.reference,
                key: "role".into(),
            },
        ])
    );
    assert_eq!(first.export_workspace(id).unwrap(), before);
    assert_eq!(first.revision(), revision);
}
