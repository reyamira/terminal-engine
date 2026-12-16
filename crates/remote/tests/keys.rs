use std::{process::Command, time::Duration};

use iroh::{
    Endpoint,
    endpoint::{Connection, RecvStream, SendStream},
};
use serde::{Serialize, de::DeserializeOwned};
use terminal_engine_remote::{
    Access, Client, Error, Host, InputStatus, KeyAction, KeyInput, Launch, MAX_INPUT, Network,
    PhysicalKey, Replica, Request, Response, SecretKey, Server, Uuid,
};

fn key(physical_key: PhysicalKey) -> KeyInput {
    KeyInput {
        action: KeyAction::Press,
        physical_key,
        modifiers: 0,
        consumed_modifiers: 0,
        unshifted_codepoint: None,
        text: String::new(),
        composing: false,
    }
}

fn receipt(status: InputStatus) -> terminal_engine::InputReceipt {
    let InputStatus::Accepted { receipt, .. } = status else {
        panic!("expected accepted input")
    };
    receipt
}

async fn title(replica: &mut Replica, client: &Client, expected: &str) {
    loop {
        if replica.cursor().is_some() {
            if replica.session().unwrap().info().title == expected {
                return;
            }
            assert!(
                !replica.is_complete(),
                "child ended before title {expected}"
            );
        }
        replica.watch(client).await.unwrap();
    }
}

#[tokio::test]
async fn live_modes_and_typed_intent_preserve_receipts_without_replaying_pty_input() {
    tokio::time::timeout(Duration::from_secs(10), async {
        // Each title acknowledges bytes read by the real child. No timer discovers readiness.
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"
            stty raw -echo
            printf '\033[?1l\033]2;ready\007'
            first=$(dd bs=1 count=3 2>/dev/null | od -An -tx1 | tr -d ' \n')
            printf '\033[?1h\033]2;normal:%s\007' "$first"
            second=$(dd bs=1 count=3 2>/dev/null | od -An -tx1 | tr -d ' \n')
            printf '\033[?1l\033]2;application:%s\007' "$second"
            last=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
            printf '\033]2;done:%s\007' "$last"
        "#,
        ]);
        let writer = SecretKey::generate();
        let reader = SecretKey::generate();
        let other = SecretKey::generate();
        let host = Host::new(vec![Launch {
            command,
            options: Default::default(),
            history: None,
        }])
        .unwrap();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            host,
            [
                (writer.public(), Access::ALL),
                (reader.public(), Access::READ_ONLY),
                (other.public(), Access::ALL),
            ]
            .into(),
            None,
        )
        .await
        .unwrap();
        let client = Client::connect(Network::direct(writer), server.addr())
            .await
            .unwrap();
        let reader = Client::connect(Network::direct(reader), server.addr())
            .await
            .unwrap();
        let other = Client::connect(Network::direct(other), server.addr())
            .await
            .unwrap();
        let Response::Sessions(ids) = client.call(Request::List).await.unwrap() else {
            panic!("expected sessions")
        };
        let session = ids[0];
        for peer in [&client, &reader, &other] {
            peer.call(Request::Attach { session }).await.unwrap();
        }
        let mut replica = Replica::new();
        title(&mut replica, &client, "ready").await;
        assert!(
            !replica
                .session()
                .unwrap()
                .input_modes()
                .unwrap()
                .cursor_keys
        );
        assert!(
            client
                .key(Uuid::new_v4(), key(PhysicalKey::ArrowUp))
                .await
                .is_err()
        );
        client.call(Request::Claim).await.unwrap();
        let id = Uuid::new_v4();
        let first = receipt(client.key(id, key(PhysicalKey::ArrowUp)).await.unwrap());
        assert_eq!(first.end - first.start, 3);
        title(&mut replica, &client, "normal:1b5b41").await;
        assert!(
            replica
                .session()
                .unwrap()
                .input_modes()
                .unwrap()
                .cursor_keys
        );
        // The same intent keeps its original evidence even after encoding modes change.
        assert_eq!(
            receipt(client.key(id, key(PhysicalKey::ArrowUp)).await.unwrap()),
            first
        );
        assert!(client.key(id, key(PhysicalKey::ArrowDown)).await.is_err());
        // Literal bytes cannot impersonate the typed intent, even with identical encoding.
        assert!(
            client
                .call(Request::Input {
                    id,
                    bytes: b"\x1b[A".to_vec()
                })
                .await
                .is_err()
        );
        assert!(reader.key(id, key(PhysicalKey::ArrowUp)).await.is_err());
        assert!(reader.call(Request::Receipt { id }).await.is_err());
        assert!(other.key(id, key(PhysicalKey::ArrowUp)).await.is_err());
        assert!(matches!(
            other.call(Request::Receipt { id }).await.unwrap(),
            Response::Input(InputStatus::Unknown)
        ));
        let mut oversized = key(PhysicalKey::Unidentified);
        oversized.text = "x".repeat(MAX_INPUT + 1);
        assert!(client.key(Uuid::new_v4(), oversized).await.is_err());
        let second = receipt(
            client
                .key(Uuid::new_v4(), key(PhysicalKey::ArrowUp))
                .await
                .unwrap(),
        );
        assert_eq!(second.start, first.end);
        title(&mut replica, &client, "application:1b4f41").await;
        assert!(
            !replica
                .session()
                .unwrap()
                .input_modes()
                .unwrap()
                .cursor_keys
        );
        client.disconnect().await;
        client.reconnect().await.unwrap();
        assert!(
            client
                .key(Uuid::new_v4(), key(PhysicalKey::ArrowUp))
                .await
                .is_err()
        );
        let Response::Input(status) = client.call(Request::Receipt { id }).await.unwrap() else {
            panic!("expected retained receipt")
        };
        assert_eq!(receipt(status), first);
        client.call(Request::Claim).await.unwrap();
        let mut released = key(PhysicalKey::ArrowUp);
        released.action = KeyAction::Release;
        let empty = receipt(client.key(Uuid::new_v4(), released).await.unwrap());
        assert_eq!(empty.start, second.end);
        assert_eq!(empty.end, empty.start);
        let mut last = key(PhysicalKey::Z);
        last.text = "z".into();
        last.unshifted_codepoint = Some('z');
        receipt(client.key(Uuid::new_v4(), last).await.unwrap());
        title(&mut replica, &client, "done:7a").await;
        reader.close().await;
        other.close().await;
        client.close().await;
        server.shutdown().await;
    })
    .await
    .expect("typed key PTY deadline");
}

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
async fn a_lost_key_acknowledgement_never_replays_on_reconnect() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
        let peer_endpoint = endpoint.clone();
        let id = Uuid::new_v4();
        let peer = tokio::spawn(async move {
            let (connection, _send, mut recv) = accept(&peer_endpoint).await;
            match receive::<Request>(&mut recv).await {
                Request::Key {
                    id: observed,
                    event,
                } => {
                    assert_eq!(observed, id);
                    assert_eq!(event.physical_key, PhysicalKey::ArrowUp);
                }
                other => panic!("expected typed key, got {other:?}"),
            }
            connection.close(1u32.into(), b"lost key acknowledgement");
            let (connection, mut send_stream, mut recv) = accept(&peer_endpoint).await;
            assert!(matches!(receive::<Request>(&mut recv).await, Request::List));
            send(&mut send_stream, &Response::Sessions(Vec::new())).await;
            connection.closed().await;
        });
        let client = Client::connect(Network::direct(SecretKey::generate()), endpoint.addr())
            .await
            .unwrap();
        assert!(matches!(
            client.key(id, key(PhysicalKey::ArrowUp)).await,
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
    .expect("typed key recovery deadline");
}

#[tokio::test]
async fn kitty_expansion_over_the_encoded_limit_admits_no_prefix() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"
            stty raw -echo
            printf '\033[>31u\033]2;kitty-ready\007'
            byte=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
            printf '\033]2;received:%s\007' "$byte"
        "#,
        ]);
        let writer = SecretKey::generate();
        let host = Host::new(vec![Launch {
            command,
            options: Default::default(),
            history: None,
        }])
        .unwrap();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            host,
            [(writer.public(), Access::ALL)].into(),
            None,
        )
        .await
        .unwrap();
        let client = Client::connect(Network::direct(writer), server.addr())
            .await
            .unwrap();
        let Response::Sessions(ids) = client.call(Request::List).await.unwrap() else {
            panic!("expected sessions")
        };
        client
            .call(Request::Attach { session: ids[0] })
            .await
            .unwrap();
        let mut replica = Replica::new();
        title(&mut replica, &client, "kitty-ready").await;
        client.call(Request::Claim).await.unwrap();
        let mut expanded = key(PhysicalKey::Unidentified);
        expanded.unshifted_codepoint = Some('x');
        expanded.text = "x".repeat(MAX_INPUT);
        let id = Uuid::new_v4();
        assert!(matches!(client.key(id, expanded).await,
            Err(Error::Remote(message)) if message.contains("encoded key exceeds MAX_INPUT")));
        assert!(matches!(
            client.call(Request::Receipt { id }).await.unwrap(),
            Response::Input(InputStatus::Unknown)
        ));
        client
            .call(Request::Input {
                id: Uuid::new_v4(),
                bytes: b"z".to_vec(),
            })
            .await
            .unwrap();
        // Any admitted prefix from the rejected key would replace this first byte.
        title(&mut replica, &client, "received:7a").await;
        client.close().await;
        server.shutdown().await;
    })
    .await
    .expect("typed key encoded limit deadline");
}
