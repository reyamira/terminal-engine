use super::*;
use crate::Error;
use std::{
    future::Future,
    pin::pin,
    task::{Context, Waker},
};

async fn disconnected_target() -> TargetClient {
    let key = SecretKey::generate();
    let addr = EndpointAddr::from(SecretKey::generate().public())
        .with_ip_addr("127.0.0.1:9".parse().unwrap());
    let session = terminal_engine::Session::replay(Default::default())
        .unwrap()
        .id();
    TargetClient::connect(addr, key, SecretKey::generate().public(), session)
        .await
        .unwrap()
}

#[tokio::test]
async fn cancelled_claim_and_close_preserve_uncertainty_and_block_input() {
    let mut target = disconnected_target().await;
    {
        let mut claim = pin!(target.claim());
        assert!(
            claim
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert_eq!(target.lease(), LeaseState::Uncertain);
    assert!(matches!(
        target.input(Uuid::new_v4(), b"never send".to_vec()).await,
        Err(Error::Invalid(_))
    ));
    {
        let mut close = pin!(target.close());
        assert!(
            close
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert!(target.is_closed());
    assert_eq!(target.lease(), LeaseState::Uncertain);
    assert!(matches!(target.sync().await, Err(Error::Disconnected(_))));
    assert!(matches!(target.claim().await, Err(Error::Disconnected(_))));
}

#[tokio::test]
async fn precancelled_waits_preserve_replica_and_acknowledged_lease() {
    let mut target = disconnected_target().await;
    target.control.lease = LeaseState::Held;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(target.watch_cancellable(&cancel).await.unwrap(), None);
    assert_eq!(target.sync_cancellable(&cancel).await.unwrap(), None);
    assert_eq!(target.lease(), LeaseState::Held);
    assert_eq!(target.replica().cursor(), None);
    // A fresh wait is still possible. Dropping it cannot retain false lease evidence.
    {
        let cancel = CancellationToken::new();
        let mut watch = pin!(target.watch_cancellable(&cancel));
        assert!(
            watch
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert_eq!(target.lease(), LeaseState::Uncertain);
}

#[tokio::test]
async fn closing_an_unclaimed_target_does_not_close_shared_device_client() {
    use crate::device::{Config, Control, Device, registry};
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("device");
    registry::initialize(&path).unwrap();
    let device = Device::start(&path, Config::default()).await.unwrap();
    let raw = Arc::new(
        DeviceClient::new(device.local_addr().clone(), SecretKey::generate())
            .await
            .unwrap(),
    );
    let session = terminal_engine::Session::replay(Default::default())
        .unwrap()
        .id();
    let mut target = TargetClient::new(raw.clone(), device.id(), session);
    assert!(matches!(target.close().await, Err(Error::Denied)));
    assert!(target.is_closed());
    assert_eq!(target.lease(), LeaseState::Uncertain);
    // An authenticated rejection proves the raw transport still works.
    assert!(matches!(raw.call(Control::Hosts).await, Err(Error::Denied)));
    raw.close().await;
    device.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_subscription_cancellation_does_not_release_acknowledged_authority() {
    let mut control = disconnected_target().await.into_control();
    control.lease = LeaseState::Held;
    let cursor = crate::Cursor {
        session: control.session_id(),
        sequence: 0,
    };
    {
        let mut watch = pin!(control.watch(cursor));
        assert!(
            watch
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert_eq!(control.lease(), LeaseState::Held);
}

#[tokio::test]
async fn cancelled_submission_keeps_its_explicit_id_for_receipt_queries() {
    let mut control = disconnected_target().await.into_control();
    control.lease = LeaseState::Held;
    let id = Uuid::new_v4();
    {
        let mut input = pin!(control.input(id, b"uncertain".to_vec()));
        assert!(
            input
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert_eq!(control.lease(), LeaseState::Uncertain);
    assert_eq!(control.uncertainty_id(), Some(id));
    {
        let mut receipt = pin!(control.receipt(id));
        assert!(
            receipt
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert_eq!(control.uncertainty_id(), Some(id));
    assert_eq!(control.lease(), LeaseState::Uncertain);
}

#[tokio::test]
async fn device_reconnect_and_close_release_unobserved_handoff_authority() {
    use crate::{
        Access,
        device::{Config, Control, Device, Grant, Identity, control, registry},
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let base = tempfile::tempdir().unwrap();
        let host_path = base.path().join("host");
        let device_path = base.path().join("device");
        registry::initialize(&host_path).unwrap();
        registry::initialize(&device_path).unwrap();
        let host = Device::start(
            &host_path,
            Config {
                commands: vec![vec!["/bin/cat".into()]],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let device = Device::start(&device_path, Config::default())
            .await
            .unwrap();
        let grant = || Grant {
            access: Access {
                write: true,
                ..Access::READ_ONLY
            },
            session: None,
            expires: None,
        };
        let invite = control(
            &host_path,
            Control::Invite {
                name: "controller".into(),
                grant: grant(),
                ttl: 60,
                automatic: true,
            },
        )
        .await
        .unwrap();
        let approval = control(
            &device_path,
            Control::Redeem {
                ticket: invite.as_str().unwrap().into(),
                name: "host".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(approval["approved"], true);
        let mut clients = Vec::new();
        for name in ["writer", "successor"] {
            let client = Arc::new(
                DeviceClient::new(device.local_addr().clone(), SecretKey::generate())
                    .await
                    .unwrap(),
            );
            control(
                &device_path,
                Control::SetApp {
                    id: client.id(),
                    identity: Identity {
                        name: name.into(),
                        grant: grant(),
                    },
                },
            )
            .await
            .unwrap();
            clients.push(client);
        }
        let session = clients[0].sessions(host.id()).await.unwrap()[0];
        let mut writer = Target::device(clients[0].clone(), host.id())
            .attach_control(session)
            .await
            .unwrap();
        let mut successor = Target::device(clients[1].clone(), host.id())
            .attach_control(session)
            .await
            .unwrap();
        let participant = successor.collaboration().await.unwrap().you;
        writer.claim().await.unwrap();
        writer.handoff(participant).await.unwrap();
        // A successful broker sync must not restore stale local writer evidence.
        writer.lease = LeaseState::Held;
        writer.sync(None).await.unwrap();
        assert_eq!(writer.lease(), LeaseState::Unclaimed);
        successor.sync(None).await.unwrap();
        assert_eq!(successor.lease(), LeaseState::Unclaimed);
        successor.reconnect().await.unwrap();
        assert_eq!(successor.lease(), LeaseState::Unclaimed);
        writer.claim().await.unwrap();
        writer.handoff(participant).await.unwrap();
        successor.close().await.unwrap();
        writer.claim().await.unwrap();
        writer.resize(92, 28).await.unwrap();
        writer.close().await.unwrap();
        for client in clients {
            client.close().await;
        }
        device.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
    })
    .await
    .expect("device authority recovery deadline");
}
