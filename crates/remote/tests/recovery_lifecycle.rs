use std::time::Duration;

mod legacy_peer;
use legacy_peer::{accept, receive, send};
use terminal_engine_remote::{
    Client, Network, Request, Response, SecretKey, SessionId, Uuid,
    recovery::{Config, Controller},
};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn automatic_recovery_follows_loss_and_cancellation_closes_unpublished_setup() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let endpoint = legacy_peer::bind(Network::direct(SecretKey::generate())).await;
        let peer_endpoint = endpoint.clone();
        let session: SessionId = serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap();
        let (disconnect, disconnected) = tokio::sync::oneshot::channel();
        let (started, setup_started) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let (connection, mut sender, mut receiver) = accept(&peer_endpoint).await;
            assert!(matches!(
                receive::<Request>(&mut receiver).await,
                Request::Attach { .. }
            ));
            send(&mut sender, &Response::Attached(session)).await;
            disconnected.await.unwrap();
            connection.close(1u32.into(), b"native connection loss");
            let setup = peer_endpoint.accept().await.unwrap().await.unwrap();
            let (_sender, mut receiver) = setup.accept_bi().await.unwrap();
            receive::<serde_json::Value>(&mut receiver).await;
            // Hold the initialization reply at a deterministic protocol boundary.
            started.send(()).unwrap();
            setup.closed().await;
        });
        let client = Client::connect(Network::direct(SecretKey::generate()), endpoint.addr())
            .await
            .unwrap();
        let controller = Controller::attach(client.clone(), session, Config::default())
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let running = controller.clone();
        let stopped = cancel.clone();
        let task = tokio::spawn(async move { running.run(&stopped).await });
        disconnect.send(()).unwrap();
        setup_started.await.unwrap();
        cancel.cancel();
        task.await.unwrap().unwrap();
        peer.await.unwrap();
        client.close().await;
        endpoint.close().await;
    })
    .await
    .expect("automatic recovery cancellation deadline");
}
