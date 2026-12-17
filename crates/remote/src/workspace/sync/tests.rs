use super::*;
use crate::{Network, SecretKey, workspace::storage::SaveFailure};
use std::{fs, net::Ipv4Addr};

#[derive(Clone, Copy, Debug)]
enum Change {
    Create,
    Update,
    Delete,
}

async fn endpoint() -> Endpoint {
    Network::direct(SecretKey::generate())
        .bind_workspace()
        .await
        .unwrap()
}

fn address(endpoint: &Endpoint) -> EndpointAddr {
    let port = endpoint
        .bound_sockets()
        .into_iter()
        .find(|addr| addr.is_ipv4())
        .unwrap()
        .port();
    EndpointAddr::from(endpoint.id()).with_ip_addr((Ipv4Addr::LOCALHOST, port).into())
}

async fn pair(
    host: &Endpoint,
    guest: &Endpoint,
    left: &Mutex<Store>,
    right: &Mutex<Store>,
    offer: &mut Sync,
    reply: &mut Sync,
    cancel: &CancellationToken,
) -> (Result<Stopped>, Result<Stopped>) {
    tokio::join!(
        async {
            offer
                .accept(host.accept().await.unwrap(), host.id(), left, cancel)
                .await
        },
        reply.connect(guest, address(host), right, cancel),
    )
}

async fn confirmed(receiver: &mut watch::Receiver<Arc<Snapshot>>, expected: &Snapshot) {
    loop {
        if receiver.borrow_and_update().as_ref() == expected {
            return;
        }
        receiver.changed().await.unwrap();
    }
}

async fn storage_failure_recovery(failure: SaveFailure) {
    tokio::time::timeout(Duration::from_secs(10), async {
        let host = endpoint().await;
        let guest = endpoint().await;
        let limits = Limits::default();
        for change in [Change::Create, Change::Update, Change::Delete] {
            let directory = tempfile::tempdir().unwrap();
            let left_path = directory.path().join("left");
            let right_path = directory.path().join("right");
            let mut left = Store::open(&left_path, limits).unwrap();
            let mut right = Store::open(&right_path, limits).unwrap();
            let unrelated_id = left.create("unrelated").unwrap();
            let unrelated = left.export_workspace(unrelated_id).unwrap();
            let (id, common) = match change {
                Change::Create => {
                    let id = right.create("project").unwrap();
                    (id, Snapshot::absent(id))
                }
                Change::Update | Change::Delete => {
                    let id = left.create("project").unwrap();
                    let common = left.export_workspace(id).unwrap();
                    right
                        .import_workspace(&Snapshot::absent(id), &common, guest.id())
                        .unwrap();
                    match change {
                        Change::Update => {
                            left.rename(id, "local-name").unwrap();
                            right
                                .set_metadata(id, [("color".into(), "blue".into())].into())
                                .unwrap();
                        }
                        Change::Delete => right.delete(id).unwrap(),
                        Change::Create => unreachable!(),
                    }
                    (id, common)
                }
            };
            let local = left.export_workspace(id).unwrap();
            let incoming = right.export_workspace(id).unwrap();
            let merged = common.merge(&local, &incoming).unwrap().into_owned();
            let revision = left.revision();
            let bytes = fs::read(left_path.join("workspaces.json")).unwrap();
            let changed = left.subscribe();
            left.storage.fail_next_save(failure);
            let left = Mutex::new(left);
            let right = Mutex::new(right);
            let mut offer = Sync::new(guest.id(), common.clone(), limits).unwrap();
            let mut reply = Sync::new(host.id(), common.clone(), limits).unwrap();
            let mut host_baseline = offer.subscribe_baseline();
            let mut guest_baseline = reply.subscribe_baseline();
            let cancel = CancellationToken::new();
            let (a, b) = pair(
                &host, &guest, &left, &right, &mut offer, &mut reply, &cancel,
            )
            .await;
            if failure == SaveFailure::DirectorySync {
                assert!(matches!(a, Err(Error::Uncertain(_))), "{change:?}: {a:?}");
                assert_eq!(left.lock().await.export_workspace(id).unwrap(), merged);
                assert_eq!(left.lock().await.revision(), revision + 1);
                assert!(changed.has_changed().unwrap());
                assert_eq!(*changed.borrow(), revision + 1);
            } else {
                assert!(matches!(a, Err(Error::Io(_))), "{change:?}: {a:?}");
                assert_eq!(left.lock().await.export_workspace(id).unwrap(), local);
                assert_eq!(left.lock().await.revision(), revision);
                assert!(!changed.has_changed().unwrap());
                assert_eq!(fs::read(left_path.join("workspaces.json")).unwrap(), bytes);
            }
            assert!(b.is_err(), "{change:?}: {b:?}");
            assert_eq!(offer.common(), &common);
            assert_eq!(reply.common(), &common);
            assert!(!host_baseline.has_changed().unwrap());
            assert!(!guest_baseline.has_changed().unwrap());
            assert_eq!(
                left.lock().await.export_workspace(unrelated_id).unwrap(),
                unrelated
            );

            // Visible imports cannot become acknowledged just because replay is a no-op.
            if failure == SaveFailure::DirectorySync {
                left.lock()
                    .await
                    .storage
                    .fail_next_save(SaveFailure::DirectorySync);
                let (a, b) = pair(
                    &host, &guest, &left, &right, &mut offer, &mut reply, &cancel,
                )
                .await;
                assert!(matches!(a, Err(Error::Uncertain(_))), "{change:?}: {a:?}");
                assert!(b.is_err());
                assert_eq!(left.lock().await.revision(), revision + 1);
                assert_eq!(offer.common(), &common);
                assert_eq!(reply.common(), &common);
                assert!(!host_baseline.has_changed().unwrap());
                assert!(!guest_baseline.has_changed().unwrap());
            }

            // Reopening does not prove directory durability either.
            drop(left.into_inner());
            let mut left = Store::open(&left_path, limits).unwrap();
            assert_eq!(
                left.revision(),
                revision + u64::from(failure == SaveFailure::DirectorySync)
            );
            assert_eq!(
                &left.export_workspace(id).unwrap(),
                if failure == SaveFailure::DirectorySync {
                    &merged
                } else {
                    &local
                }
            );
            assert_eq!(left.export_workspace(unrelated_id).unwrap(), unrelated);
            if failure == SaveFailure::DirectorySync {
                left.storage.fail_next_save(SaveFailure::DirectorySync);
                assert!(matches!(
                    left.import_workspace(&common, &common, host.id()),
                    Err(Error::Uncertain(_))
                ));
                left.storage.fail_next_save(SaveFailure::DirectorySync);
            }
            let left = Mutex::new(left);
            if failure == SaveFailure::DirectorySync {
                let (a, b) = pair(
                    &host, &guest, &left, &right, &mut offer, &mut reply, &cancel,
                )
                .await;
                assert!(matches!(a, Err(Error::Uncertain(_))), "{change:?}: {a:?}");
                assert!(b.is_err());
                assert_eq!(offer.common(), &common);
                assert_eq!(reply.common(), &common);
            }

            // Both peers explicitly resume with the exact retained baseline.
            let ((a, b), ()) = tokio::join!(
                pair(
                    &host, &guest, &left, &right, &mut offer, &mut reply, &cancel
                ),
                async {
                    tokio::join!(
                        confirmed(&mut host_baseline, &merged),
                        confirmed(&mut guest_baseline, &merged),
                    );
                    cancel.cancel();
                }
            );
            assert!(matches!(a, Ok(Stopped::Cancelled)), "{change:?}: {a:?}");
            assert!(matches!(b, Ok(Stopped::Cancelled)), "{change:?}: {b:?}");
            assert_eq!(offer.common(), &merged);
            assert_eq!(reply.common(), &merged);
            assert_eq!(left.lock().await.revision(), revision + 1);
            assert_eq!(left.lock().await.export_workspace(id).unwrap(), merged);
            assert_eq!(right.lock().await.export_workspace(id).unwrap(), merged);
            drop(left.into_inner());
            drop(right.into_inner());
            let left = Store::open(&left_path, limits).unwrap();
            let right = Store::open(&right_path, limits).unwrap();
            assert_eq!(left.export_workspace(id).unwrap(), merged);
            assert_eq!(right.export_workspace(id).unwrap(), merged);
            assert_eq!(left.export_workspace(unrelated_id).unwrap(), unrelated);
            assert_eq!(left.revision(), revision + 1);
        }
        tokio::join!(host.close(), guest.close());
    })
    .await
    .expect("workspace storage failure recovery deadline");
}

#[tokio::test]
async fn sync_import_file_sync_failure_preserves_catalog_and_baseline() {
    storage_failure_recovery(SaveFailure::FileSync).await;
}

#[tokio::test]
async fn sync_import_replacement_failure_preserves_catalog_and_baseline() {
    storage_failure_recovery(SaveFailure::Replace).await;
}

#[tokio::test]
async fn sync_import_directory_sync_failure_requires_durability_before_acknowledgement() {
    storage_failure_recovery(SaveFailure::DirectorySync).await;
}
