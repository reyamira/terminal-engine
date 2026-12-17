use std::{net::Ipv4Addr, sync::Arc, time::Duration};
use terminal_engine_remote::{
    EndpointAddr, Error, Network, SecretKey,
    workspace::{
        Conflict, Limits, Member, Reconcile, Relationship, Snapshot, Store,
        exchange::Exchange,
        sync::{Stopped, Sync},
    },
};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn paired_workspaces_reconcile_without_sharing_terminal_authority() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let limits = Limits::default();
        let directory = tempfile::tempdir().unwrap();
        let mut left = Store::open(&directory.path().join("left"), limits).unwrap();
        let mut right = Store::open(&directory.path().join("right"), limits).unwrap();
        let id = left.create("project").unwrap();
        let common = left.export_workspace(id).unwrap();
        let host = Network::direct(SecretKey::generate())
            .bind_workspace()
            .await
            .unwrap();
        let guest = Network::direct(SecretKey::generate())
            .bind_workspace()
            .await
            .unwrap();
        let port = host
            .bound_sockets()
            .into_iter()
            .find(|addr| addr.is_ipv4())
            .unwrap()
            .port();
        let addr = EndpointAddr::from(host.id()).with_ip_addr((Ipv4Addr::LOCALHOST, port).into());
        right
            .import_workspace(&Snapshot::absent(id), &common, guest.id())
            .unwrap();
        left.rename(id, "renamed").unwrap();
        right
            .set_metadata(id, [("color".into(), "blue".into())].into())
            .unwrap();
        let local = left.export_workspace(id).unwrap();
        let remote = right.export_workspace(id).unwrap();
        let offer = Exchange::new(guest.id(), &common, &local, limits).unwrap();
        let reply = Exchange::new(host.id(), &common, &remote, limits).unwrap();
        let (received, returned) = tokio::join!(
            async { offer.accept(host.accept().await.unwrap()).await },
            reply.connect(&guest, addr.clone()),
        );
        assert_eq!(received.as_ref().unwrap(), &remote);
        assert_eq!(returned.as_ref().unwrap(), &local);
        assert_eq!(
            left.import_workspace(&common, &received.unwrap(), host.id())
                .unwrap(),
            Reconcile::Applied
        );
        assert_eq!(
            right
                .import_workspace(&common, &returned.unwrap(), guest.id())
                .unwrap(),
            Reconcile::Applied
        );
        assert_eq!(
            left.export_workspace(id).unwrap(),
            right.export_workspace(id).unwrap()
        );
        assert_eq!(right.get(id).unwrap().name(), "renamed");
        assert_eq!(left.get(id).unwrap().metadata()["color"], "blue");

        // Same two peers, but disagreement on the baseline must block exchange.
        let stale = Exchange::new(guest.id(), &Snapshot::absent(id), &local, limits).unwrap();
        let (a, b) = tokio::join!(
            async { stale.accept(host.accept().await.unwrap()).await },
            reply.connect(&guest, addr.clone()),
        );
        assert!(a.is_err() && b.is_err());
        let other = Exchange::new(SecretKey::generate().public(), &common, &local, limits).unwrap();
        let (a, b) = tokio::join!(
            async { other.accept(host.accept().await.unwrap()).await },
            reply.connect(&guest, addr.clone()),
        );
        assert!(matches!(a, Err(Error::Denied)) && b.is_err());
        assert!(matches!(
            other.connect(&guest, addr.clone()).await,
            Err(Error::Denied)
        ));
        assert!(
            guest
                .connect(addr, terminal_engine_remote::TERMINAL_ALPN)
                .await
                .is_err()
        );
        tokio::join!(host.close(), guest.close());
    })
    .await
    .expect("workspace exchange deadline");
}

async fn local_endpoint() -> iroh::Endpoint {
    Network::direct(SecretKey::generate())
        .bind_workspace()
        .await
        .unwrap()
}

fn local_address(endpoint: &iroh::Endpoint) -> EndpointAddr {
    let port = endpoint
        .bound_sockets()
        .into_iter()
        .find(|addr| addr.is_ipv4())
        .unwrap()
        .port();
    EndpointAddr::from(endpoint.id()).with_ip_addr((Ipv4Addr::LOCALHOST, port).into())
}

async fn confirmed(receiver: &mut watch::Receiver<Arc<Snapshot>>, expected: &Snapshot) {
    loop {
        if receiver.borrow_and_update().as_ref() == expected {
            return;
        }
        receiver.changed().await.unwrap();
    }
}

#[tokio::test]
async fn continuous_workspace_sync_is_bilateral_and_cancellable() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let limits = Limits::default();
        let directory = tempfile::tempdir().unwrap();
        let mut left = Store::open(&directory.path().join("left"), limits).unwrap();
        let mut right = Store::open(&directory.path().join("right"), limits).unwrap();
        let host = local_endpoint().await;
        let guest = local_endpoint().await;
        let address = local_address(&host);
        let id = left.create("project").unwrap();
        let common = left.export_workspace(id).unwrap();
        right
            .import_workspace(&Snapshot::absent(id), &common, guest.id())
            .unwrap();
        let left = Arc::new(Mutex::new(left));
        let right = Arc::new(Mutex::new(right));
        let mut offer = Sync::new(guest.id(), common.clone(), limits).unwrap();
        let mut reply = Sync::new(host.id(), common, limits).unwrap();
        let mut host_baseline = offer.subscribe_baseline();
        let mut guest_baseline = reply.subscribe_baseline();
        let stop_host = CancellationToken::new();
        let stop_guest = CancellationToken::new();
        let server = tokio::spawn({
            let host = host.clone();
            let left = left.clone();
            let stop = stop_host.clone();
            async move {
                let result = offer
                    .accept(host.accept().await.unwrap(), host.id(), &left, &stop)
                    .await;
                (offer, result)
            }
        });
        let client = tokio::spawn({
            let guest = guest.clone();
            let right = right.clone();
            let stop = stop_guest.clone();
            async move {
                let result = reply.connect(&guest, address, &right, &stop).await;
                (reply, result)
            }
        });

        // Each direction edits after the previous shared baseline is confirmed.
        left.lock().await.rename(id, "renamed").unwrap();
        let renamed = left.lock().await.export_workspace(id).unwrap();
        tokio::join!(
            confirmed(&mut host_baseline, &renamed),
            confirmed(&mut guest_baseline, &renamed)
        );
        right
            .lock()
            .await
            .set_metadata(id, [("color".into(), "blue".into())].into())
            .unwrap();
        let colored = right.lock().await.export_workspace(id).unwrap();
        tokio::join!(
            confirmed(&mut host_baseline, &colored),
            confirmed(&mut guest_baseline, &colored)
        );

        // Published is local state, not a transferable permission or relationship.
        let reference = terminal_engine_remote::mobility::SessionRef {
            owner: host.id(),
            session: serde_json::from_value(serde_json::json!(
                terminal_engine_remote::Uuid::new_v4()
            ))
            .unwrap(),
        };
        left.lock()
            .await
            .put_member(
                id,
                Member {
                    reference,
                    relationship: Relationship::Published,
                    metadata: Default::default(),
                },
            )
            .unwrap();
        let member = left.lock().await.export_workspace(id).unwrap();
        tokio::join!(
            confirmed(&mut host_baseline, &member),
            confirmed(&mut guest_baseline, &member)
        );
        assert_eq!(
            right.lock().await.get(id).unwrap().members()[0].relationship,
            Relationship::Remote
        );

        // Hold both storage locks so neither round can capture only one edit.
        {
            let mut left = left.lock().await;
            let mut right = right.lock().await;
            left.rename(id, "both-edited").unwrap();
            right
                .set_metadata(id, [("color".into(), "green".into())].into())
                .unwrap();
        }
        let mut expected = Store::open(&directory.path().join("expected"), limits).unwrap();
        expected
            .import_workspace(&Snapshot::absent(id), &member, host.id())
            .unwrap();
        expected.rename(id, "both-edited").unwrap();
        expected
            .set_metadata(id, [("color".into(), "green".into())].into())
            .unwrap();
        let merged = expected.export_workspace(id).unwrap();
        tokio::join!(
            confirmed(&mut host_baseline, &merged),
            confirmed(&mut guest_baseline, &merged)
        );
        assert_eq!(left.lock().await.export_workspace(id).unwrap(), merged);
        assert_eq!(right.lock().await.export_workspace(id).unwrap(), merged);

        // No terminal protocol is exposed by the dedicated sync endpoint.
        assert!(
            guest
                .connect(local_address(&host), terminal_engine_remote::TERMINAL_ALPN)
                .await
                .is_err()
        );
        let revisions = (left.lock().await.revision(), right.lock().await.revision());
        stop_host.cancel();
        stop_guest.cancel();
        let (offer, a) = server.await.unwrap();
        let (reply, b) = client.await.unwrap();
        assert!(matches!(a, Ok(Stopped::Cancelled)));
        assert!(matches!(b, Ok(Stopped::Cancelled)));
        assert_eq!(offer.common(), &merged);
        assert_eq!(reply.common(), &merged);
        assert_eq!(
            revisions,
            (left.lock().await.revision(), right.lock().await.revision())
        );
        tokio::join!(host.close(), guest.close());
    })
    .await
    .expect("continuous workspace sync deadline");
}

#[tokio::test]
async fn continuous_workspace_sync_preserves_conflicts_and_rejects_wrong_history_or_peer() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let limits = Limits::default();
        let directory = tempfile::tempdir().unwrap();
        let mut left = Store::open(&directory.path().join("left"), limits).unwrap();
        let mut right = Store::open(&directory.path().join("right"), limits).unwrap();
        let host = local_endpoint().await;
        let guest = local_endpoint().await;
        let address = local_address(&host);
        let id = left.create("project").unwrap();
        let common = left.export_workspace(id).unwrap();
        right
            .import_workspace(&Snapshot::absent(id), &common, guest.id())
            .unwrap();
        left.rename(id, "left-edit").unwrap();
        right.rename(id, "right-edit").unwrap();
        let local = left.export_workspace(id).unwrap();
        let remote = right.export_workspace(id).unwrap();
        let revisions = (left.revision(), right.revision());
        let left = Mutex::new(left);
        let right = Mutex::new(right);
        let cancel = CancellationToken::new();
        let mut offer = Sync::new(guest.id(), common.clone(), limits).unwrap();
        let mut reply = Sync::new(host.id(), common.clone(), limits).unwrap();
        let (a, b) = tokio::join!(
            async {
                offer
                    .accept(host.accept().await.unwrap(), host.id(), &left, &cancel)
                    .await
            },
            reply.connect(&guest, address.clone(), &right, &cancel),
        );
        for (result, expected_local, expected_remote) in
            [(a, &local, &remote), (b, &remote, &local)]
        {
            let Ok(Stopped::Conflicts(conflicts)) = result else {
                panic!("missing preserved conflict: {result:?}")
            };
            assert_eq!(conflicts.fields, vec![Conflict::Name]);
            assert_eq!(&conflicts.local, expected_local);
            assert_eq!(&conflicts.incoming, expected_remote);
            assert_eq!(conflicts.common, common);
        }
        assert_eq!(offer.common(), &common);
        assert_eq!(reply.common(), &common);

        let mut stale = Sync::new(host.id(), Snapshot::absent(id), limits).unwrap();
        let (a, b) = tokio::join!(
            async {
                offer
                    .accept(host.accept().await.unwrap(), host.id(), &left, &cancel)
                    .await
            },
            stale.connect(&guest, address.clone(), &right, &cancel),
        );
        assert!(a.is_err() && b.is_err());
        let mut denied = Sync::new(SecretKey::generate().public(), common, limits).unwrap();
        let (a, b) = tokio::join!(
            async {
                denied
                    .accept(host.accept().await.unwrap(), host.id(), &left, &cancel)
                    .await
            },
            reply.connect(&guest, address.clone(), &right, &cancel),
        );
        assert!(matches!(a, Err(Error::Denied)) && b.is_err());
        assert!(matches!(
            denied.connect(&guest, address, &right, &cancel).await,
            Err(Error::Denied)
        ));
        assert_eq!(left.lock().await.export_workspace(id).unwrap(), local);
        assert_eq!(right.lock().await.export_workspace(id).unwrap(), remote);
        assert_eq!(
            revisions,
            (left.lock().await.revision(), right.lock().await.revision())
        );
        tokio::join!(host.close(), guest.close());
    })
    .await
    .expect("workspace sync rejection deadline");
}

#[tokio::test]
async fn continuous_workspace_sync_rejects_invalid_frames_before_import() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let limits = Limits::default();
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(&directory.path().join("catalog"), limits).unwrap();
        let id = store.create("project").unwrap();
        let common = store.export_workspace(id).unwrap();
        let revision = store.revision();
        let digest = blake3::hash(&common.to_bytes(limits).unwrap());
        let store = Mutex::new(store);
        let host = local_endpoint().await;
        let guest = local_endpoint().await;
        let address = local_address(&host);
        let cancel = CancellationToken::new();
        let mut sync = Sync::new(guest.id(), common.clone(), limits).unwrap();
        let wrong_id = Snapshot::absent(terminal_engine_remote::workspace::WorkspaceId(
            terminal_engine_remote::Uuid::new_v4(),
        ))
        .to_bytes(limits)
        .unwrap();
        for payload in [None, Some(wrong_id)] {
            let (result, ()) = tokio::join!(
                async {
                    sync.accept(host.accept().await.unwrap(), host.id(), &store, &cancel)
                        .await
                },
                async {
                    let connection = guest
                        .connect(
                            address.clone(),
                            terminal_engine_remote::workspace::sync::ALPN,
                        )
                        .await
                        .unwrap();
                    let (mut tx, mut rx) = connection.open_bi().await.unwrap();
                    tx.write_all(&[1]).await.unwrap();
                    let mut ready = [0];
                    rx.read_exact(&mut ready).await.unwrap();
                    assert_eq!(ready, [1]);
                    tx.write_all(digest.as_bytes()).await.unwrap();
                    let mut baseline = [0; 32];
                    rx.read_exact(&mut baseline).await.unwrap();
                    assert_eq!(&baseline, digest.as_bytes());
                    let length = payload
                        .as_ref()
                        .map_or(u64::MAX, |bytes| bytes.len() as u64);
                    tx.write_all(&length.to_be_bytes()).await.unwrap();
                    if let Some(bytes) = payload {
                        tx.write_all(&bytes).await.unwrap();
                    }
                    connection.closed().await;
                },
            );
            assert!(matches!(result, Err(Error::Invalid(_))), "{result:?}");
            assert_eq!(store.lock().await.revision(), revision);
            assert_eq!(store.lock().await.export_workspace(id).unwrap(), common);
            assert_eq!(sync.common(), &common);
        }
        tokio::join!(host.close(), guest.close());
    })
    .await
    .expect("invalid workspace frame deadline");
}
