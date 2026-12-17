use std::{net::Ipv4Addr, time::Duration};
use terminal_engine_remote::{
    EndpointAddr, Error, Network, SecretKey,
    workspace::{Limits, Reconcile, Snapshot, Store, exchange::Exchange},
};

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
