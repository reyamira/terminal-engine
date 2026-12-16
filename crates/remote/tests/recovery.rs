use std::{collections::HashMap, time::Duration};

use iroh::{
    Endpoint,
    endpoint::{Connection, RecvStream, SendStream},
};
use serde::{Serialize, de::DeserializeOwned};
use terminal_engine_remote::{
    Access, Client, Error, Host, InputStatus, Launch, Lifecycle, Network, Request, Response,
    SecretKey, Server, Uuid,
};
use tokio::sync::oneshot;

fn network(seed: u8) -> Network {
    Network::direct(SecretKey::from_bytes(&[seed; 32]))
}

// These peers use real local QUIC sockets and the public protocol. They can
// deliberately lose a response after receiving a mutation, unlike a mock call.
async fn receive<T: DeserializeOwned>(recv: &mut RecvStream) -> T {
    let mut size = [0; 4];
    recv.read_exact(&mut size).await.unwrap();
    let mut bytes = vec![0; u32::from_be_bytes(size) as usize];
    recv.read_exact(&mut bytes).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}
async fn send(send: &mut SendStream, value: &impl Serialize) {
    let bytes = serde_json::to_vec(value).unwrap();
    send.write_all(&(bytes.len() as u32).to_be_bytes())
        .await
        .unwrap();
    send.write_all(&bytes).await.unwrap();
}
async fn accept(endpoint: &Endpoint) -> (Connection, SendStream, RecvStream) {
    let connection = endpoint.accept().await.unwrap().await.unwrap();
    let (mut send_stream, mut recv) = connection.accept_bi().await.unwrap();
    assert!(matches!(receive::<Request>(&mut recv).await, Request::List));
    send(&mut send_stream, &Response::Sessions(Vec::new())).await;
    (connection, send_stream, recv)
}

#[tokio::test]
async fn uncertain_input_is_not_replayed_after_real_connection_loss() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let endpoint = network(71).bind().await.unwrap();
        let addr = endpoint.addr();
        let peer_endpoint = endpoint.clone();
        let id = Uuid::new_v4();
        let peer = tokio::spawn(async move {
            let (connection, _send, mut recv) = accept(&peer_endpoint).await;
            match receive::<Request>(&mut recv).await {
                Request::Input {
                    id: observed,
                    bytes,
                } => {
                    assert_eq!(observed, id);
                    assert_eq!(bytes, b"only once\n");
                }
                other => panic!("expected input, got {other:?}"),
            }
            // The request arrived, but its acknowledgement is lost.
            connection.close(1u32.into(), b"lost input acknowledgement");
            let (connection, mut send_stream, mut recv) = accept(&peer_endpoint).await;
            // Reconnect initialization and the retried safe call are both List.
            // An automatic input replay would fail this assertion.
            assert!(matches!(receive::<Request>(&mut recv).await, Request::List));
            send(&mut send_stream, &Response::Sessions(Vec::new())).await;
            connection.closed().await;
        });
        let client = Client::connect(network(72), addr).await.unwrap();
        assert!(matches!(
            client
                .call(Request::Input {
                    id,
                    bytes: b"only once\n".to_vec()
                })
                .await,
            Err(Error::Uncertain(_))
        ));
        assert!(matches!(
            client.call(Request::List).await.unwrap(),
            Response::Sessions(_)
        ));
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    })
    .await
    .expect("local input recovery deadline");
}

#[tokio::test]
async fn cancelling_an_inflight_command_closes_its_uncertain_connection() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let endpoint = network(73).bind().await.unwrap();
        let addr = endpoint.addr();
        let peer_endpoint = endpoint.clone();
        let (observed, received) = oneshot::channel();
        let (closed, closure) = oneshot::channel();
        let peer = tokio::spawn(async move {
            let (connection, _send, mut recv) = accept(&peer_endpoint).await;
            assert!(matches!(
                receive::<Request>(&mut recv).await,
                Request::Input { .. }
            ));
            observed.send(()).unwrap();
            connection.closed().await;
            closed.send(()).unwrap();
            let (connection, mut send_stream, mut recv) = accept(&peer_endpoint).await;
            assert!(matches!(receive::<Request>(&mut recv).await, Request::List));
            send(&mut send_stream, &Response::Sessions(Vec::new())).await;
            connection.closed().await;
        });
        let client = Client::connect(network(74), addr).await.unwrap();
        let mut call = Box::pin(client.call(Request::Input {
            id: Uuid::new_v4(),
            bytes: b"uncertain".to_vec(),
        }));
        tokio::select! {
            result = &mut call => panic!("command completed without a response: {result:?}"),
            result = received => result.unwrap(),
        }
        drop(call);
        closure.await.unwrap();
        assert!(matches!(
            client.call(Request::List).await.unwrap(),
            Response::Sessions(_)
        ));
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    })
    .await
    .expect("local cancellation recovery deadline");
}

#[tokio::test]
async fn watch_uses_an_independent_stream_and_cancellation_releases_it() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let endpoint = network(75).bind().await.unwrap();
        let addr = endpoint.addr();
        let peer_endpoint = endpoint.clone();
        let session = serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap();
        let (observed, received) = oneshot::channel();
        let (closed, closure) = oneshot::channel();
        let peer = tokio::spawn(async move {
            let (connection, mut command_send, mut command_recv) = accept(&peer_endpoint).await;
            let (_watch_send, mut watch_recv) = connection.accept_bi().await.unwrap();
            assert!(matches!(
                receive::<Request>(&mut watch_recv).await,
                Request::Watch { .. }
            ));
            observed.send(()).unwrap();
            assert!(matches!(
                receive::<Request>(&mut command_recv).await,
                Request::List
            ));
            send(&mut command_send, &Response::Sessions(Vec::new())).await;
            assert!(watch_recv.read_chunk(1).await.is_err());
            assert!(connection.close_reason().is_none());
            closed.send(()).unwrap();
            assert!(matches!(
                receive::<Request>(&mut command_recv).await,
                Request::List
            ));
            send(&mut command_send, &Response::Sessions(Vec::new())).await;
            connection.closed().await;
        });
        let client = Client::connect(network(76), addr).await.unwrap();
        let mut watch = Box::pin(client.call(Request::Watch {
            since: terminal_engine_remote::Cursor {
                session,
                sequence: 0,
            },
        }));
        tokio::select! {
            result = &mut watch => panic!("watch completed without an update: {result:?}"),
            result = received => result.unwrap(),
        }
        assert!(matches!(
            client.call(Request::List).await.unwrap(),
            Response::Sessions(_)
        ));
        drop(watch);
        closure.await.unwrap();
        client.call(Request::List).await.unwrap();
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    })
    .await
    .expect("local watch cancellation deadline");
}

#[cfg(unix)]
#[tokio::test]
async fn reconnect_restores_attachment_but_not_writer_authority() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let client_network = network(78);
        let peer = client_network.secret.public();
        let host = Host::new(vec![Launch {
            command: std::process::Command::new("/bin/cat"),
            options: terminal_engine::SessionOptions::default(),
            history: None,
        }])
        .unwrap();
        let server = Server::bind(
            network(77),
            host,
            HashMap::from([(peer, Access::ALL)]),
            None,
        )
        .await
        .unwrap();
        let client = Client::connect(client_network, server.addr())
            .await
            .unwrap();
        let Response::Sessions(sessions) = client.call(Request::List).await.unwrap() else {
            panic!("expected sessions")
        };
        let session = sessions[0];
        client.call(Request::Attach { session }).await.unwrap();
        client.call(Request::Claim).await.unwrap();
        let id = Uuid::new_v4();
        let Response::Input(InputStatus::Accepted { receipt, .. }) = client
            .call(Request::Input {
                id,
                bytes: b"recorded\n".to_vec(),
            })
            .await
            .unwrap()
        else {
            panic!("expected input receipt")
        };
        client.disconnect().await;
        assert_eq!(client.lifecycle(), Lifecycle::Disconnected);
        let Response::Update(update) = client.call(Request::Sync { since: None }).await.unwrap()
        else {
            panic!("expected restored attachment")
        };
        assert_eq!(update.cursor.session, session);
        assert!(matches!(
            client
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"must not write\n".to_vec()
                })
                .await,
            Err(Error::Remote(_))
        ));
        let Response::Input(InputStatus::Accepted {
            receipt: recovered, ..
        }) = client.call(Request::Receipt { id }).await.unwrap()
        else {
            panic!("expected retained input receipt")
        };
        assert_eq!(
            serde_json::to_value(receipt).unwrap(),
            serde_json::to_value(recovered).unwrap()
        );
        let mut events = client.path_events().await.unwrap();
        assert!(
            client
                .paths()
                .await
                .unwrap()
                .iter()
                .any(|path| path.direct && path.selected)
        );
        client.network_change().await.unwrap();
        client.close().await;
        assert_eq!(client.lifecycle(), Lifecycle::Closed);
        assert!(client.reconnect().await.is_err());
        assert!(client.call(Request::List).await.is_err());
        // Native event streams terminate on closure, without a polling task.
        while futures_util::StreamExt::next(&mut events).await.is_some() {}
        server.shutdown().await;
    })
    .await
    .expect("local attachment recovery deadline");
}

#[tokio::test]
async fn watch_reconnects_after_a_real_transport_failure() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let endpoint = network(79).bind().await.unwrap();
        let addr = endpoint.addr();
        let peer_endpoint = endpoint.clone();
        let session = serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap();
        let cursor = terminal_engine_remote::Cursor { session, sequence: 0 };
        let peer = tokio::spawn(async move {
            let (connection, _command_send, _command_recv) = accept(&peer_endpoint).await;
            let (_send, mut recv) = connection.accept_bi().await.unwrap();
            let Request::Watch { since } = receive::<Request>(&mut recv).await else {
                panic!("expected initial watch");
            };
            assert_eq!(since, cursor);
            connection.close(1u32.into(), b"watch transport lost");

            let (connection, _command_send, _command_recv) = accept(&peer_endpoint).await;
            let (mut send_stream, mut recv) = connection.accept_bi().await.unwrap();
            let Request::Watch { since } = receive::<Request>(&mut recv).await else {
                panic!("expected recovered watch");
            };
            assert_eq!(since, cursor);
            send(&mut send_stream, &Response::Update(terminal_engine_remote::Update {
                cursor: terminal_engine_remote::Cursor { session, sequence: 1 },
                change: terminal_engine_remote::Change::Delta(vec![
                    terminal_engine_remote::Delta::Output(b"recovered".to_vec()),
                ]),
                exit_code: None,
                drained: false,
                exited: false,
            })).await;
            connection.closed().await;
        });
        let client = Client::connect(network(80), addr).await.unwrap();
        let Response::Update(update) = client.call(Request::Watch { since: cursor }).await.unwrap() else {
            panic!("expected recovered watch update");
        };
        assert_eq!(update.cursor.session, session);
        assert_eq!(update.cursor.sequence, 1);
        let terminal_engine_remote::Change::Delta(deltas) = update.change else {
            panic!("expected recovered delta");
        };
        assert!(matches!(&deltas[..], [terminal_engine_remote::Delta::Output(bytes)] if bytes == b"recovered"));
        client.close().await;
        peer.await.unwrap();
        endpoint.close().await;
    }).await.expect("local watch recovery deadline");
}
