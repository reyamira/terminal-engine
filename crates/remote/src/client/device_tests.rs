use super::*;
use crate::{Network, Response, SecretKey, device::discovery::Discovery};

#[tokio::test]
async fn private_lookup_and_client_close_preserve_shared_endpoint() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
        server.set_alpns(vec![crate::TERMINAL_ALPN.to_vec()]);
        let discovery = Discovery::default();
        discovery.remember(server.addr());
        let endpoint = Network::direct(SecretKey::generate())
            .bind_device(&discovery)
            .await
            .unwrap();
        let server_task = tokio::spawn({
            let server = server.clone();
            async move {
                for _ in 0..2 {
                    let connection = network::accept(server.accept().await.unwrap())
                        .await
                        .unwrap();
                    let mut wire = network::accept_stream(&connection).await.unwrap();
                    assert!(matches!(
                        network::receive::<Request>(&mut wire).await.unwrap(),
                        Request::List
                    ));
                    network::send(&mut wire, &Response::Sessions(Vec::new()))
                        .await
                        .unwrap();
                    connection.closed().await;
                }
            }
        });
        let addr = EndpointAddr::from(server.id());
        let first = Client::connect_on(endpoint.clone(), addr.clone())
            .await
            .unwrap();
        first.close().await;
        assert!(!endpoint.is_closed());
        let second = Client::connect_on(endpoint.clone(), addr).await.unwrap();
        second.close().await;
        server_task.await.unwrap();
        tokio::join!(endpoint.close(), server.close());
    })
    .await
    .expect("private shared endpoint deadline");
}
