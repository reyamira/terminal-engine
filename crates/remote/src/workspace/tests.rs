use super::*;
use crate::{
    Access, Host, Launch, SecretKey,
    target::{LeaseState, Target},
};
use std::{
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

fn reference(byte: u8) -> SessionRef {
    SessionRef {
        owner: SecretKey::from_bytes(&[byte; 32]).public(),
        session: serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap(),
    }
}

fn member(reference: SessionRef) -> Member {
    Member {
        reference,
        relationship: Relationship::Local,
        metadata: BTreeMap::new(),
    }
}

#[test]
fn durable_identity_membership_and_group_lifecycle() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog");
    let mut store = Store::open(&path, Limits::default()).unwrap();
    let id = store.create("build").unwrap();
    let reference = reference(1);
    let mut membership = member(reference);
    membership.relationship = Relationship::Published;
    membership.metadata.insert("role".into(), "primary".into());
    store.put_member(id, membership).unwrap();
    store.rename(id, "release").unwrap();
    store.set_lifecycle(id, Lifecycle::Archived).unwrap();
    drop(store);
    let mut store = Store::open(&path, Limits::default()).unwrap();
    let workspace = store.named("release").unwrap();
    assert_eq!(workspace.id(), id);
    assert_eq!(workspace.lifecycle(), Lifecycle::Archived);
    assert_eq!(workspace.members()[0].reference, reference);
    assert_eq!(workspace.members()[0].metadata["role"], "primary");
    assert_eq!(workspace.members()[0].relationship, Relationship::Published);
    assert_eq!(store.containing(reference).next().unwrap().id(), id);
    store.set_lifecycle(id, Lifecycle::Active).unwrap();
    store.remove_member(id, reference).unwrap();
    assert!(store.containing(reference).next().is_none());
    store.delete(id).unwrap();
    drop(store);
    assert!(
        Store::open(&path, Limits::default())
            .unwrap()
            .workspaces()
            .is_empty()
    );
}

#[test]
fn rejected_transactions_preserve_disk_revision_and_membership() {
    let directory = tempfile::tempdir().unwrap();
    let mut limits = Limits::default();
    limits.max_members = 1;
    limits.max_metadata_bytes_per_workspace = 8;
    let mut store = Store::open(&directory.path().join("catalog"), limits).unwrap();
    let first = store.create("first").unwrap();
    let second = store.create("second").unwrap();
    let membership = member(reference(1));
    store.put_member(first, membership.clone()).unwrap();
    let revision = store.revision();
    let subscription = store.subscribe();
    assert!(
        store
            .set_members(first, vec![membership.clone(), membership.clone()])
            .is_err()
    );
    assert!(store.put_member(second, member(reference(2))).is_err());
    assert!(store.rename(second, "first").is_err());
    assert!(
        store
            .set_metadata(first, BTreeMap::from([("key".into(), "too large".into())]))
            .is_err()
    );
    assert_eq!(store.revision(), revision);
    assert!(!subscription.has_changed().unwrap());
    assert_eq!(store.get(first).unwrap().members(), &[membership]);
    drop(store);
    let store = Store::open(&directory.path().join("catalog"), limits).unwrap();
    assert_eq!(store.revision(), revision);
    assert!(store.get(second).unwrap().members().is_empty());
}

#[test]
fn exclusive_owner_file_budget_and_private_storage() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog");
    let mut store = Store::open(&path, Limits::default()).unwrap();
    assert!(matches!(
        Store::open(&path, Limits::default()),
        Err(Error::Busy)
    ));
    let id = store.create("persistent").unwrap();
    drop(store);
    let mut limits = Limits::default();
    limits.max_file_bytes = 1;
    assert!(Store::open(&path, limits).is_err());
    let mut store = Store::open(&path, Limits::default()).unwrap();
    store.limits.max_file_bytes = 1;
    assert!(store.rename(id, "not persisted").is_err());
    assert_eq!(store.get(id).unwrap().name(), "persistent");
    drop(store);
    assert_eq!(
        Store::open(&path, Limits::default())
            .unwrap()
            .get(id)
            .unwrap()
            .name(),
        "persistent"
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Store::open(&path, Limits::default()).is_err());
    let linked = directory.path().join("linked");
    symlink(&path, &linked).unwrap();
    assert!(Store::open(&linked, Limits::default()).is_err());
}

#[tokio::test]
async fn bounded_cancellation_deadline_and_archive_preflight() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Store::open(&directory.path().join("catalog"), Limits::default()).unwrap();
    let id = store.create("bounded").unwrap();
    store
        .set_members(id, (1..=3).map(|byte| member(reference(byte))).collect())
        .unwrap();
    let workspace = store.get(id).unwrap();
    let attempts = AtomicUsize::new(0);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let batch = Batch::attach(workspace, BatchLimits::default(), &cancel, |_| {
        attempts.fetch_add(1, Ordering::SeqCst);
        async { Err(Error::Denied) }
    })
    .await
    .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    assert!(
        batch
            .attachments()
            .iter()
            .all(|attachment| attachment.client().is_none() && attachment.error().is_some())
    );
    let limits = BatchLimits {
        max_attached: 2,
        ..BatchLimits::default()
    };
    assert!(
        Batch::attach(workspace, limits, &CancellationToken::new(), |_| async {
            Err(Error::Denied)
        })
        .await
        .is_err()
    );
    let concurrent = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let limits = BatchLimits {
        max_parallel: 2,
        member_timeout: Duration::from_millis(20),
        ..BatchLimits::default()
    };
    let batch = Batch::attach(workspace, limits, &CancellationToken::new(), |_| async {
        let current = concurrent.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(current, Ordering::SeqCst);
        tokio::task::yield_now().await;
        concurrent.fetch_sub(1, Ordering::SeqCst);
        std::future::pending::<Result<Target>>().await
    })
    .await
    .unwrap();
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert!(
        batch
            .attachments()
            .iter()
            .all(|attachment| matches!(attachment.error(), Some(Error::Disconnected(_))))
    );
    store.set_lifecycle(id, Lifecycle::Archived).unwrap();
    assert!(
        Batch::attach(
            store.get(id).unwrap(),
            BatchLimits::default(),
            &CancellationToken::new(),
            |_| async { Err(Error::Denied) }
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn partial_attachment_recovery_retains_grants_and_never_claims() {
    let launches = (0..2)
        .map(|_| {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "printf workspace"]);
            Launch {
                command,
                options: Default::default(),
                history: None,
            }
        })
        .collect();
    let host = Arc::new(Host::new(launches).unwrap());
    let owner = SecretKey::generate().public();
    let sessions = host.sessions(owner).await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut store = Store::open(&directory.path().join("catalog"), Limits::default()).unwrap();
    let id = store.create("group").unwrap();
    store
        .set_members(
            id,
            sessions
                .iter()
                .map(|session| {
                    member(SessionRef {
                        owner,
                        session: *session,
                    })
                })
                .collect(),
        )
        .unwrap();
    let denied = sessions[1];
    let cancel = CancellationToken::new();
    let discovered = store
        .get(id)
        .unwrap()
        .discover(BatchLimits::default(), &cancel, |_| async {
            Ok(Target::local(host.clone(), Access::READ_ONLY))
        })
        .await
        .unwrap();
    assert!(
        discovered
            .iter()
            .all(|discovery| matches!(discovery.available, Ok(true)))
    );
    let mut wrong_relationship = store.get(id).unwrap().clone();
    wrong_relationship.members[0].relationship = Relationship::Remote;
    let discovered = wrong_relationship
        .discover(BatchLimits::default(), &cancel, |_| async {
            Ok(Target::local(host.clone(), Access::READ_ONLY))
        })
        .await
        .unwrap();
    assert!(matches!(discovered[0].available, Err(Error::Denied)));
    let mut batch = Batch::attach(
        store.get(id).unwrap(),
        BatchLimits::default(),
        &cancel,
        |member| {
            let host = host.clone();
            async move {
                if member.reference.session == denied {
                    Err(Error::Denied)
                } else {
                    Ok(Target::local(host, Access::READ_ONLY))
                }
            }
        },
    )
    .await
    .unwrap();
    assert!(batch.attachments()[0].client().is_some());
    assert!(matches!(
        batch.attachments()[1].error(),
        Some(Error::Denied)
    ));
    batch
        .recover(&cancel, |_| async {
            Ok(Target::local(host.clone(), Access::READ_ONLY))
        })
        .await;
    assert!(
        batch
            .attachments()
            .iter()
            .all(|attachment| attachment.error().is_none())
    );
    for attachment in batch.attachments_mut() {
        let client = attachment.client_mut().unwrap();
        assert_eq!(client.lease(), LeaseState::Unclaimed);
        assert!(matches!(client.claim().await, Err(Error::Denied)));
    }
    batch.close().await;
    assert!(
        batch
            .attachments()
            .iter()
            .all(|attachment| attachment.client().unwrap().is_closed())
    );
}
