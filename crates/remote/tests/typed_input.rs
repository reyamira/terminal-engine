use std::{process::Command, time::Duration};
mod legacy_peer;
use terminal_engine_remote::{
    Access, Client, Error, Host, InputStatus, Launch, MAX_INPUT, MouseInput, Network, Replica,
    Request, Response, SecretKey, Server, Uuid,
};

fn mouse() -> MouseInput {
    MouseInput {
        action: "press".into(),
        button: "left".into(),
        column: 0,
        row: 0,
        column_fraction: 0.5,
        row_fraction: 0.5,
        modifiers: 0,
    }
}

fn receipt(status: InputStatus) -> terminal_engine::InputReceipt {
    let InputStatus::Accepted { receipt, .. } = status else {
        panic!("accepted receipt")
    };
    receipt
}

async fn title(replica: &mut Replica, client: &Client, expected: &str) {
    loop {
        if replica.cursor().is_some() {
            if replica.session().unwrap().info().title == expected {
                return;
            }
            assert!(!replica.is_complete(), "child exited before {expected}");
        }
        replica.watch(client).await.unwrap();
    }
}

#[tokio::test]
async fn approved_paste_mouse_and_focus_encode_at_host_without_replay() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"
            stty raw -echo
            printf '\033[?2004h\033[?1000h\033[?1006h\033[?1004h\033]2;ready\007'
            paste=$(dd bs=1 count=15 2>/dev/null | od -An -tx1 | tr -d ' \n')
            printf '\033[?2004l\033]2;paste:%s\007' "$paste"
            mouse=$(dd bs=1 count=9 2>/dev/null | od -An -tx1 | tr -d ' \n')
            focus=$(dd bs=1 count=3 2>/dev/null | od -An -tx1 | tr -d ' \n')
            printf '\033[?1000l\033[?1004l\033]2;reports:%s:%s\007' "$mouse" "$focus"
            dd bs=1 count=1 >/dev/null 2>&1
        "#,
        ]);
        let key = SecretKey::generate();
        let reader_key = SecretKey::generate();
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
                (key.public(), Access::ALL),
                (reader_key.public(), Access::READ_ONLY),
            ]
            .into(),
            None,
        )
        .await
        .unwrap();
        let client = Client::connect(Network::direct(key), server.addr())
            .await
            .unwrap();
        let reader = Client::connect(Network::direct(reader_key), server.addr())
            .await
            .unwrap();
        let Response::Sessions(ids) = client.call(Request::List).await.unwrap() else {
            panic!("sessions")
        };
        let session = ids[0];
        client.call(Request::Attach { session }).await.unwrap();
        reader.call(Request::Attach { session }).await.unwrap();
        let mut replica = Replica::new();
        title(&mut replica, &client, "ready").await;
        assert!(client.focus(Uuid::new_v4(), true).await.is_err());
        client.call(Request::Claim).await.unwrap();
        for request in [
            Request::Paste {
                id: Uuid::new_v4(),
                bytes: b"a\nb".to_vec(),
                approved: false,
                bracketed: true,
            },
            Request::Paste {
                id: Uuid::new_v4(),
                bytes: b"a\nb".to_vec(),
                approved: true,
                bracketed: false,
            },
            Request::Paste {
                id: Uuid::new_v4(),
                bytes: vec![b'x'; MAX_INPUT],
                approved: true,
                bracketed: true,
            },
        ] {
            assert!(client.call(request).await.is_err());
        }
        for event in [
            MouseInput {
                column: u32::MAX,
                ..mouse()
            },
            MouseInput {
                row: u32::MAX,
                ..mouse()
            },
            MouseInput {
                column_fraction: 1.0,
                ..mouse()
            },
            MouseInput {
                action: "inject".into(),
                ..mouse()
            },
            MouseInput {
                button: "inject".into(),
                ..mouse()
            },
            MouseInput {
                modifiers: 16,
                ..mouse()
            },
        ] {
            assert!(client.mouse(Uuid::new_v4(), event).await.is_err());
        }
        for request in [
            Request::Paste {
                id: Uuid::new_v4(),
                bytes: b"a\nb".to_vec(),
                approved: true,
                bracketed: true,
            },
            Request::Mouse {
                id: Uuid::new_v4(),
                event: mouse(),
            },
            Request::Focus {
                id: Uuid::new_v4(),
                focused: true,
            },
        ] {
            assert!(matches!(reader.call(request).await, Err(Error::Denied)));
        }
        let paste_id = Uuid::new_v4();
        let paste = receipt(
            client
                .paste(paste_id, b"a\nb".to_vec(), true)
                .await
                .unwrap(),
        );
        assert_eq!(paste.start, 0);
        assert_eq!(paste.end - paste.start, 15);
        title(
            &mut replica,
            &client,
            "paste:1b5b3230307e610a621b5b3230317e",
        )
        .await;
        // The host has changed modes. Replay returns the original receipt, not new encoding.
        assert_eq!(
            receipt(
                client
                    .paste(paste_id, b"a\nb".to_vec(), true)
                    .await
                    .unwrap()
            ),
            paste
        );
        assert!(
            client
                .paste(paste_id, b"changed".to_vec(), false)
                .await
                .is_err()
        );
        let mouse_id = Uuid::new_v4();
        let pointer = receipt(client.mouse(mouse_id, mouse()).await.unwrap());
        assert_eq!(pointer.start, paste.end);
        assert_eq!(pointer.end - pointer.start, 9);
        let focus_id = Uuid::new_v4();
        let focus = receipt(client.focus(focus_id, true).await.unwrap());
        assert_eq!(focus.start, pointer.end);
        assert_eq!(focus.end - focus.start, 3);
        title(&mut replica, &client, "reports:1b5b3c303b313b314d:1b5b49").await;
        assert_eq!(
            receipt(client.mouse(mouse_id, mouse()).await.unwrap()),
            pointer
        );
        assert_eq!(receipt(client.focus(focus_id, true).await.unwrap()), focus);
        let empty_focus = receipt(client.focus(Uuid::new_v4(), false).await.unwrap());
        assert_eq!(empty_focus.start, focus.end);
        assert_eq!(empty_focus.end, focus.end);
        let empty_mouse = receipt(client.mouse(Uuid::new_v4(), mouse()).await.unwrap());
        assert_eq!(empty_mouse.start, focus.end);
        assert_eq!(empty_mouse.end, focus.end);
        assert!(client.focus(mouse_id, true).await.is_err());
        client.reconnect().await.unwrap();
        for (id, expected) in [(paste_id, paste), (mouse_id, pointer), (focus_id, focus)] {
            let Response::Input(status) = client.call(Request::Receipt { id }).await.unwrap()
            else {
                panic!("receipt")
            };
            assert_eq!(receipt(status), expected);
        }
        assert!(
            client
                .paste(Uuid::new_v4(), b"unclaimed".to_vec(), false)
                .await
                .is_err()
        );
        client.disconnect().await;
        reader.disconnect().await;
        server.shutdown().await;
    })
    .await
    .expect("typed input deadline");
}

#[tokio::test]
async fn legacy_host_refuses_typed_input_without_literal_fallback_or_stream_damage() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let endpoint = legacy_peer::bind(Network::direct(SecretKey::generate())).await;
        let peer_endpoint = endpoint.clone();
        let peer = tokio::spawn(async move {
            let (connection, mut send, mut recv) = legacy_peer::accept(&peer_endpoint).await;
            // Only this subsequent read may reach the old host.
            assert!(matches!(
                legacy_peer::receive::<Request>(&mut recv).await,
                Request::List
            ));
            legacy_peer::send(&mut send, &Response::Sessions(Vec::new())).await;
            connection.closed().await;
        });
        let client = Client::connect(Network::direct(SecretKey::generate()), endpoint.addr())
            .await
            .unwrap();
        assert!(matches!(
            client
                .paste(Uuid::new_v4(), b"approved".to_vec(), false)
                .await,
            Err(Error::Engine(error)) if error.kind() == terminal_engine::ErrorKind::Unsupported
        ));
        assert!(matches!(
            client.mouse(Uuid::new_v4(), mouse()).await,
            Err(Error::Engine(error)) if error.kind() == terminal_engine::ErrorKind::Unsupported
        ));
        assert!(matches!(
            client.focus(Uuid::new_v4(), true).await,
            Err(Error::Engine(error)) if error.kind() == terminal_engine::ErrorKind::Unsupported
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
    .expect("legacy typed input refusal deadline");
}
