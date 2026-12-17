#![cfg(feature = "device")]

use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use terminal_engine_remote::{
    Access, Client, EndpointAddr, Network, Replica, Request, Response, SecretKey, SessionId, Uuid,
    device::{
        Config, Control, Device, Grant, Guest, Identity, control, now,
        registry::{self, Registry},
    },
    read_key,
};

fn temporary(session: SessionId, write: bool, history: bool) -> Identity {
    Identity {
        name: "guest".into(),
        grant: Grant {
            access: Access {
                write,
                history,
                files: false,
            },
            session: Some(session),
            expires: Some(now() + 60),
        },
    }
}

fn registry() -> (tempfile::TempDir, PathBuf, Registry, EndpointAddr) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("host");
    registry::initialize(&dir).unwrap();
    let addr = EndpointAddr::new(read_key(&dir.join("device.key")).unwrap().public());
    let registry = Registry::open(&dir).unwrap();
    (root, dir, registry, addr)
}

#[test]
fn guest_authority_is_one_shot_immutable_and_separate_from_enrollment() {
    let (_root, dir, registry, addr) = registry();
    let session: SessionId =
        serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"").unwrap();
    let first = SecretKey::generate().public();
    let second = SecretKey::generate().public();
    let offer = temporary(session, true, true);
    let ticket = registry.share(addr.clone(), offer.clone(), 60).unwrap();
    assert!(registry.redeem_guest(first, &ticket).unwrap());
    assert!(registry.redeem_guest(second, &ticket).is_err());
    assert!(registry.snapshot().devices.is_empty());
    assert!(
        !registry.snapshot().guests[&first]
            .identity
            .grant
            .access
            .write
    );
    assert!(registry.guest_control(first, true).is_err());
    registry.request_guest_control(first).unwrap();
    registry.guest_control(first, true).unwrap();
    assert_eq!(
        registry.snapshot().guests[&first].identity.grant,
        offer.grant
    );
    assert!(
        registry
            .device(
                first,
                Some(Identity {
                    name: "widen".into(),
                    grant: Grant {
                        access: Access::ALL,
                        session: None,
                        expires: None,
                    }
                })
            )
            .is_err()
    );
    assert!(registry.app(first, Some(offer.clone())).is_err());
    assert!(registry.publisher(first, offer.clone()).is_err());
    assert!(registry.import_tailnet(first, offer.clone()).is_err());

    let ticket = registry.share(addr.clone(), offer.clone(), 60).unwrap();
    registry.redeem_guest(second, &ticket).unwrap();
    registry.request_guest_control(second).unwrap();
    registry.guest_control(second, true).unwrap();
    assert!(
        !registry.snapshot().guests[&first]
            .identity
            .grant
            .access
            .write
    );
    assert_eq!(
        registry.snapshot().guests[&second].identity.grant,
        offer.grant
    );
    let reopened = Registry::open(&dir).unwrap();
    assert!(
        reopened
            .redeem_guest(SecretKey::generate().public(), &ticket)
            .is_err()
    );
    assert_eq!(
        reopened.snapshot().guests[&second].identity.grant,
        offer.grant
    );
    registry.revoke_guest(second).unwrap();
    assert!(registry.request_guest_control(second).is_err());
    assert!(!registry.terminal_grants().contains_key(&second));

    let ticket = registry.share(addr.clone(), offer.clone(), 60).unwrap();
    registry.revoke_invitation(&ticket).unwrap();
    assert!(
        registry
            .redeem_guest(SecretKey::generate().public(), &ticket)
            .is_err()
    );
    assert!(registry.share(addr.clone(), offer.clone(), 0).is_err());
    let mut invalid = offer.clone();
    invalid.grant.access.files = true;
    assert!(registry.share(addr.clone(), invalid, 60).is_err());
    let mut invalid = offer.clone();
    invalid.grant.expires = None;
    assert!(registry.share(addr.clone(), invalid, 60).is_err());

    let permanent = SecretKey::generate().public();
    registry.device(permanent, Some(offer.clone())).unwrap();
    let ticket = registry.share(addr.clone(), offer.clone(), 60).unwrap();
    assert!(registry.redeem_guest(permanent, &ticket).is_err());
    assert_eq!(registry.snapshot().devices[&permanent].grant, offer.grant);
    let ticket = registry.invite(addr, offer, 60, true).unwrap();
    assert!(
        registry
            .redeem_guest(SecretKey::generate().public(), &ticket)
            .is_err()
    );
    assert!(
        registry
            .redeem(SecretKey::generate().public(), &ticket)
            .unwrap()
    );
}

async fn start() -> (tempfile::TempDir, PathBuf, Device, Vec<SessionId>) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("host");
    registry::initialize(&dir).unwrap();
    let device = Device::start(
        &dir,
        Config {
            commands: vec![vec!["/bin/cat".into()], vec!["/bin/cat".into()]],
            history: true,
            #[cfg(feature = "directory")]
            directory: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let sessions = serde_json::from_value(control(&dir, Control::Sessions).await.unwrap()).unwrap();
    (root, dir, device, sessions)
}

async fn invite(dir: &Path, session: SessionId, history: bool, ttl: u64) -> String {
    control(
        dir,
        Control::ShareHistory {
            name: "observer".into(),
            session,
            write: true,
            history,
            ttl,
        },
    )
    .await
    .unwrap()
    .as_str()
    .unwrap()
    .to_owned()
}

#[tokio::test]
async fn independent_guests_require_control_consent_and_revocation_closes_watches() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (_root, dir, device, sessions) = start().await;
        let ticket = invite(&dir, sessions[0], false, 60).await;
        let first = Guest::join(&ticket, Vec::new()).await.unwrap();
        assert!(Guest::join(&ticket, Vec::new()).await.is_err());
        let second = Guest::join(&invite(&dir, sessions[0], true, 60).await, Vec::new()).await.unwrap();
        assert_ne!(first.id(), second.id());
        assert_eq!(first.session(), sessions[0]);
        assert!(matches!(first.client().call(Request::List).await.unwrap(), Response::Sessions(ids) if ids == vec![sessions[0]]));
        assert!(control(&dir, Control::Status).await.unwrap()["devices"].as_object().unwrap().is_empty());
        let permanent_key = SecretKey::generate();
        let permanent_id = permanent_key.public();
        control(&dir, Control::SetDevice { id: permanent_id, identity: Identity {
            name: "permanent".into(), grant: Grant { access: Access::ALL, session: None, expires: None },
        } }).await.unwrap();
        let permanent = Client::connect(Network::direct(permanent_key), registry::destination(&ticket).unwrap()).await.unwrap();
        permanent.call(Request::Attach { session: sessions[0] }).await.unwrap();
        permanent.call(Request::Claim).await.unwrap();
        for request in [Request::Attach { session: sessions[1] }, Request::Claim,
            Request::History { after: None, limit: 1 },
            Request::Download { name: "private".into(), offset: 0 },
            Request::Resize { columns: 40, rows: 10 }]
        {
            assert!(first.client().call(request).await.is_err());
        }
        let mut a = Replica::new();
        let mut b = Replica::new();
        a.sync(first.client()).await.unwrap();
        b.sync(second.client()).await.unwrap();
        assert_ne!(a.session().unwrap().id(), b.session().unwrap().id());
        assert!(matches!(second.client().call(Request::History { after: None, limit: 1 }).await.unwrap(), Response::History(_)));
        assert!(second.client().call(Request::Download { name: "private".into(), offset: 0 }).await.is_err());
        assert!(control(&dir, Control::ApproveGuestControl { id: first.id(), write: true }).await.is_err());
        first.request_control().await.unwrap();
        let sharing = |session| control(&dir, Control::Sharing { session });
        let shared: registry::Sharing = serde_json::from_value(sharing(sessions[0]).await.unwrap()).unwrap();
        assert!(shared.guests[&first.id()].control_requested);
        assert!(!shared.guests[&first.id()].identity.grant.access.write);
        let other: registry::Sharing = serde_json::from_value(sharing(sessions[1]).await.unwrap()).unwrap();
        assert!(other.guests.is_empty());
        assert!(other.devices[&permanent_id].grant.access.write);
        assert!(first.client().call(Request::Claim).await.is_err());
        control(&dir, Control::ApproveGuestControl { id: first.id(), write: true }).await.unwrap();
        first.client().reconnect().await.unwrap();
        assert!(first.client().call(Request::Claim).await.is_err());
        permanent.call(Request::Release).await.unwrap();
        assert!(matches!(first.client().call(Request::Claim).await.unwrap(), Response::Ok));
        second.request_control().await.unwrap();
        control(&dir, Control::ApproveGuestControl { id: second.id(), write: true }).await.unwrap();
        second.client().reconnect().await.unwrap();
        assert!(matches!(second.client().call(Request::Claim).await.unwrap(), Response::Ok));
        first.client().reconnect().await.unwrap();
        assert!(first.client().call(Request::Claim).await.is_err());
        let cursor = a.cursor().unwrap();
        let (watch, revoke) = tokio::join!(
            first.client().call(Request::Watch { since: cursor }),
            control(&dir, Control::RevokeGuest { id: first.id() }),
        );
        revoke.unwrap();
        assert!(watch.is_err());
        let shared: registry::Sharing = serde_json::from_value(sharing(sessions[0]).await.unwrap()).unwrap();
        assert!(!shared.guests.contains_key(&first.id()));
        assert!(shared.guests[&second.id()].identity.grant.access.write);
        let status = control(&dir, Control::Status).await.unwrap();
        assert!(status["devices"].get(first.id().to_string()).is_none());
        assert!(status["devices"].get(second.id().to_string()).is_none());
        assert!(status["devices"].get(permanent_id.to_string()).is_some());
        assert!(status["guests"].get(first.id().to_string()).is_none());
        assert!(second.client().call(Request::Sync { since: None }).await.is_ok());
        // Real scrollback distinguishes independent viewports, not just empty screens.
        let mut view_b = b.session().unwrap().view().unwrap();
        second.client().call(Request::Input { id: Uuid::new_v4(), bytes: b"guest output\n".repeat(50) }).await.unwrap();
        while view_b.scrollback_rows().unwrap() == 0 {
            b.watch(second.client()).await.unwrap();
        }
        let third = Guest::join(&invite(&dir, sessions[0], true, 60).await, Vec::new()).await.unwrap();
        let mut c = Replica::new();
        c.sync(third.client()).await.unwrap();
        let view_c = c.session().unwrap().view().unwrap();
        view_b.scroll(terminal_engine::ScrollNavigation::Top).unwrap();
        assert!(view_b.viewport_offset().unwrap() > 0);
        assert_eq!(view_c.viewport_offset().unwrap(), 0);
        assert_eq!(a.session().unwrap().view().unwrap().viewport_offset().unwrap(), 0);
        third.close().await;
        first.close().await;
        second.close().await;
        permanent.close().await;
        device.shutdown().await.unwrap();
    }).await.expect("guest consent and revocation deadline");
}

#[tokio::test]
async fn guest_expiry_ends_an_idle_observer_without_a_followup_command() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (_root, dir, device, sessions) = start().await;
        let guest = Guest::join(&invite(&dir, sessions[0], false, 2).await, Vec::new())
            .await
            .unwrap();
        let mut replica = Replica::new();
        replica.sync(guest.client()).await.unwrap();
        assert!(
            guest
                .client()
                .call(Request::Watch {
                    since: replica.cursor().unwrap()
                })
                .await
                .is_err()
        );
        assert!(guest.request_control().await.is_err());
        guest.close().await;
        device.shutdown().await.unwrap();
    })
    .await
    .expect("guest expiry deadline");
}

#[cfg(feature = "directory")]
#[tokio::test]
async fn guest_directory_never_widens_scope_or_outlives_live_authority() {
    use terminal_engine_remote::device::DeviceClient;
    tokio::time::timeout(Duration::from_secs(5), async {
        let (root, dir, host, sessions) = start().await;
        let local_dir = root.path().join("observer");
        registry::initialize(&local_dir).unwrap();
        let observer = Device::start(
            &local_dir,
            Config {
                directory: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let ticket = invite(&dir, sessions[0], false, 60).await;
        control(
            &local_dir,
            Control::Redeem {
                ticket,
                name: "host".into(),
            },
        )
        .await
        .unwrap();
        let api = DeviceClient::new(
            observer.local_addr().clone(),
            read_key(&local_dir.join("owner.key")).unwrap(),
        )
        .await
        .unwrap();
        let entry = api.directory(host.id()).await.unwrap();
        assert_eq!(entry.sessions, [sessions[0]]);
        let snapshot = control(&dir, Control::Status).await.unwrap();
        let expiry = snapshot["guests"][observer.id().to_string()]["identity"]["grant"]["expires"]
            .as_u64()
            .unwrap();
        assert!(entry.expires <= expiry);
        assert!(
            control(
                &dir,
                Control::SetDevice {
                    id: observer.id(),
                    identity: Identity {
                        name: "widen".into(),
                        grant: Grant {
                            access: Access::ALL,
                            session: None,
                            expires: None
                        },
                    }
                }
            )
            .await
            .is_err()
        );
        let (watch, revoke) = tokio::join!(
            api.watch_directory(&entry),
            control(&dir, Control::RevokeDevice { id: observer.id() }),
        );
        revoke.unwrap();
        assert!(watch.is_err());
        assert!(api.directory(host.id()).await.is_err());
        api.close().await;
        observer.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
    })
    .await
    .expect("guest directory revocation deadline");
}
