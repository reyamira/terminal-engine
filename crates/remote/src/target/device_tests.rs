use super::*;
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
    target.lease = LeaseState::Held;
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
