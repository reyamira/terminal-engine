use super::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{self, client::IntoClientRequest},
};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
struct Fixture {
    gateway: Gateway,
    address: SocketAddr,
    token_file: PathBuf,
    _directory: TempDir,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new(blocked: bool) -> Self {
        Self::with_limits(blocked, Limits::default()).await
    }
    async fn with_limits(blocked: bool, limits: Limits) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let token_file = directory.path().join("token");
        std::fs::write(&token_file, SECRET).unwrap();
        let script = if blocked {
            "stty raw -echo; printf READY; exec sleep 30"
        } else {
            "stty -echo; printf READY; while IFS= read -r line; do printf 'RECEIVED:%s\\n' \"$line\"; done"
        };
        let session = Session::spawn_with_limits(
            vec!["/bin/sh".into(), "-c".into(), script.into()],
            80.min(limits.max_columns),
            24.min(limits.max_rows),
            limits,
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let gateway = Gateway::with_limits(session, token_file.clone(), address, limits).unwrap();
        let router = gateway.router();
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            gateway,
            address,
            token_file,
            _directory: directory,
            server,
        }
    }
    async fn socket(&self, origin: &str) -> Result<Socket, tungstenite::Error> {
        let mut request = format!("ws://{}/attach", self.address)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        tokio_tungstenite::connect_async(request)
            .await
            .map(|(socket, _)| socket)
    }
    async fn attached(&self) -> Socket {
        let mut socket = self
            .socket(&format!("http://{}", self.address))
            .await
            .unwrap();
        put(&mut socket, json!({"type":"attach","token":SECRET})).await;
        let attached = until(&mut socket, |value| value["type"] == "attached").await;
        assert_eq!(
            attached["limits"],
            serde_json::to_value(self.gateway.state.limits).unwrap()
        );
        let writer = until(&mut socket, |value| value["type"] == "writer").await;
        assert_eq!(writer["active"], false);
        until(&mut socket, |value| {
            value["type"] == "frame" && value["ansi"].as_str().unwrap().contains("READY")
        })
        .await;
        socket
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.gateway.shutdown();
        self.server.abort();
    }
}
async fn put(socket: &mut Socket, value: Value) {
    socket
        .send(tungstenite::Message::Text(value.to_string().into()))
        .await
        .unwrap();
}
async fn next(socket: &mut Socket) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let tungstenite::Message::Text(text) = message {
            return serde_json::from_str(&text).unwrap();
        }
    }
}
async fn until(socket: &mut Socket, predicate: impl Fn(&Value) -> bool) -> Value {
    loop {
        let value = next(socket).await;
        if value["type"] == "frame" {
            put(socket, json!({"type":"ack"})).await;
        }
        if predicate(&value) {
            return value;
        }
    }
}
async fn status(socket: &mut Socket, id: Uuid, final_only: bool) -> Value {
    until(socket, |value| {
        value["type"] == "receipt"
            && value["id"] == id.to_string()
            && (!final_only || value["status"] != "queued")
    })
    .await
}
async fn claim(socket: &mut Socket) {
    put(socket, json!({"type":"claim"})).await;
    until(socket, |value| {
        value["type"] == "writer" && value["active"] == true
    })
    .await;
}
async fn enter(socket: &mut Socket, seq: u64) -> Uuid {
    let id = Uuid::new_v4();
    put(socket,json!({"type":"input","id":id,"seq":seq,"kind":"key","code":"Enter","key":"Enter","action":"press","modifiers":0,"text":""})).await;
    id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authenticates_origin_and_token_before_attaching() {
    let fixture = Fixture::new(false).await;
    for origin in ["http://example.com", "null", "http://127.0.0.1:1"] {
        let error = fixture.socket(origin).await.unwrap_err();
        assert!(
            matches!(error,tungstenite::Error::Http(response) if response.status() == StatusCode::FORBIDDEN)
        );
    }
    let missing = tokio_tungstenite::connect_async(format!("ws://{}/attach", fixture.address))
        .await
        .unwrap_err();
    assert!(
        matches!(missing,tungstenite::Error::Http(response) if response.status() == StatusCode::FORBIDDEN)
    );
    let mut rebound = format!("ws://{}/attach", fixture.address)
        .into_client_request()
        .unwrap();
    rebound
        .headers_mut()
        .insert("host", "attacker.example".parse().unwrap());
    rebound
        .headers_mut()
        .insert("origin", "http://attacker.example".parse().unwrap());
    let error = tokio_tungstenite::connect_async(rebound).await.unwrap_err();
    assert!(
        matches!(error,tungstenite::Error::Http(response) if response.status() == StatusCode::FORBIDDEN)
    );
    let mut socket = fixture
        .socket(&format!("http://{}", fixture.address))
        .await
        .unwrap();
    put(&mut socket, json!({"type":"attach","token":"invalid"})).await;
    assert_eq!(next(&mut socket).await["message"], "authentication failed");
    let _ = fixture.attached().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writer_reclaim_receipts_limits_and_no_replay() {
    let fixture = Fixture::new(false).await;
    let mut writer = fixture.attached().await;
    let mut observer = fixture.attached().await;
    let rejected = Uuid::new_v4();
    put(
        &mut observer,
        json!({"type":"input","id":rejected,"seq":1,"text":"forbidden\n"}),
    )
    .await;
    assert_eq!(
        status(&mut observer, rejected, true).await["status"],
        "rejected"
    );
    claim(&mut writer).await;
    put(&mut observer, json!({"type":"claim"})).await;
    until(&mut observer, |value| {
        value["type"] == "writer" && value["active"] == false
    })
    .await;
    let id = Uuid::new_v4();
    put(
        &mut writer,
        json!({"type":"input","id":id,"seq":1,"text":"only-once"}),
    )
    .await;
    assert_eq!(status(&mut writer, id, true).await["status"], "written");
    enter(&mut writer, 2).await;
    let frame = until(&mut writer, |value| {
        value["type"] == "frame"
            && value["ansi"]
                .as_str()
                .unwrap()
                .contains("RECEIVED:only-once")
    })
    .await;
    assert_eq!(frame["columns"], 80);
    put(
        &mut writer,
        json!({"type":"input","id":id,"seq":1,"text":"only-once"}),
    )
    .await;
    assert_eq!(status(&mut writer, id, true).await["status"], "written");
    put(&mut observer, json!({"type":"receipt","id":id})).await;
    assert_eq!(status(&mut observer, id, true).await["status"], "written");
    let unknown = Uuid::new_v4();
    put(&mut observer, json!({"type":"receipt","id":unknown})).await;
    assert_eq!(
        status(&mut observer, unknown, true).await["status"],
        "unknown"
    );
    let oversized = Uuid::new_v4();
    put(
        &mut writer,
        json!({"type":"input","id":oversized,"seq":3,"text":"x".repeat(MAX_INPUT_BYTES+1)}),
    )
    .await;
    assert_eq!(
        status(&mut writer, oversized, true).await["status"],
        "rejected"
    );
    put(
        &mut writer,
        json!({"type":"resize","columns":1000,"rows":24}),
    )
    .await;
    until(&mut writer, |value| {
        value["message"] == "resize limit exceeded"
    })
    .await;
    writer.close(None).await.unwrap();
    until(&mut observer, |value| {
        value["type"] == "writer" && value["active"] == false
    })
    .await;
    claim(&mut observer).await;
    put(
        &mut observer,
        json!({"type":"resize","columns":60,"rows":12}),
    )
    .await;
    until(&mut observer, |value| {
        value["type"] == "frame" && value["columns"] == 60 && value["rows"] == 12
    })
    .await;
    let mut reconnect = fixture.attached().await;
    let id = Uuid::new_v4();
    put(
        &mut reconnect,
        json!({"type":"input","id":id,"seq":1,"text":"not-restored\n"}),
    )
    .await;
    assert_eq!(status(&mut reconnect, id, true).await["status"], "rejected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_interrupts_blocked_writes_and_notifies_receipt_observers() {
    let fixture = Fixture::new(true).await;
    let mut writer = fixture.attached().await;
    let mut observer = fixture.attached().await;
    claim(&mut writer).await;
    let mut last = Uuid::nil();
    let mut rejected = false;
    let mut accepted = Vec::new();
    for seq in 1..=MAX_PENDING_INPUTS + 6 {
        let id = Uuid::new_v4();
        let text = if seq == 1 {
            "\"".repeat(MAX_INPUT_BYTES)
        } else {
            "x".repeat(15000)
        };
        put(
            &mut writer,
            json!({"type":"input","id":id,"seq":seq,"text":text}),
        )
        .await;
        let receipt = status(&mut writer, id, false).await;
        if seq == 1 {
            assert_eq!(
                receipt["status"], "queued",
                "payload limit excludes JSON encoding overhead"
            );
        }
        if receipt["status"] == "queued" {
            last = id;
            accepted.push(id);
        }
        if receipt["status"] == "rejected" {
            rejected = true;
        }
    }
    assert!(rejected, "full input queue must reject additional work");
    put(&mut observer, json!({"type":"receipt","id":last})).await;
    assert_eq!(status(&mut observer, last, false).await["status"], "queued");
    writer.close(None).await.unwrap();
    let final_status = status(&mut observer, last, true).await;
    assert!(final_status["status"] == "rejected" || final_status["status"] == "interrupted");
    let mut updates = fixture.gateway.state.receipts.subscribe();
    tokio::time::timeout(Duration::from_secs(2), async {
        while fixture.gateway.state.access.lock().unwrap().pending != 0 {
            updates.recv().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(
        accepted
            .iter()
            .any(|id| fixture.gateway.state.receipt(*id) == ReceiptStatus::Interrupted)
    );
    claim(&mut observer).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn token_change_and_deletion_revoke_connected_and_future_peers() {
    for delete in [false, true] {
        let fixture = Fixture::new(true).await;
        let mut socket = fixture.attached().await;
        claim(&mut socket).await;
        let mut accepted = Vec::new();
        for seq in 1..=8 {
            let last = Uuid::new_v4();
            put(
                &mut socket,
                json!({"type":"input","id":last,"seq":seq,"text":"x".repeat(15000)}),
            )
            .await;
            status(&mut socket, last, false).await;
            accepted.push(last);
        }
        let mut updates = fixture.gateway.state.receipts.subscribe();
        if delete {
            std::fs::remove_file(&fixture.token_file).unwrap();
        } else {
            std::fs::write(&fixture.token_file, SECRET).unwrap();
        }
        until(&mut socket, |value| value["message"] == "token revoked").await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while accepted
                .iter()
                .any(|id| fixture.gateway.state.receipt(*id) == ReceiptStatus::Queued)
            {
                updates.recv().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert!(
            accepted
                .iter()
                .any(|id| fixture.gateway.state.receipt(*id) == ReceiptStatus::Interrupted)
        );
        let mut reconnect = fixture
            .socket(&format!("http://{}", fixture.address))
            .await
            .unwrap();
        put(&mut reconnect, json!({"type":"attach","token":SECRET})).await;
        assert_eq!(
            next(&mut reconnect).await["message"],
            "authentication failed"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receipt_window_stays_bounded_without_stale_sequence_replay() {
    let fixture = Fixture::new(false).await;
    let mut socket = fixture.attached().await;
    let first = Uuid::new_v4();
    let mut ids = Vec::new();
    for seq in 1..=MAX_RECEIPTS + 1 {
        let id = if seq == 1 { first } else { Uuid::new_v4() };
        ids.push(id);
        put(
            &mut socket,
            json!({"type":"input","id":id,"seq":seq,"text":"ignored"}),
        )
        .await;
    }
    for id in ids {
        assert_eq!(status(&mut socket, id, true).await["status"], "rejected");
    }
    assert_eq!(
        fixture.gateway.state.access.lock().unwrap().receipts.len(),
        MAX_RECEIPTS
    );
    put(
        &mut socket,
        json!({"type":"input","id":first,"seq":1,"text":"ignored"}),
    )
    .await;
    until(&mut socket, |value| {
        value["message"] == "input sequence rejected"
    })
    .await;
    assert_eq!(fixture.gateway.state.receipt(first), ReceiptStatus::Unknown);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pipelined_inputs_keep_wire_order_and_frames_wait_for_ack() {
    let fixture = Fixture::new(false).await;
    let mut socket = fixture.attached().await;
    claim(&mut socket).await;
    for (index, character) in "abcdefghijklmnopqrst".chars().enumerate() {
        put(
            &mut socket,
            json!({"type":"input","id":Uuid::new_v4(),"seq":index+1,"text":character.to_string()}),
        )
        .await;
    }
    enter(&mut socket, 21).await;
    // Do not acknowledge the first new frame until the entire line reaches the PTY.
    let frame = loop {
        let value = next(&mut socket).await;
        if value["type"] == "frame" {
            break value;
        }
    };
    let mut changes = fixture.gateway.state.session.subscribe();
    let view_id = u64::MAX;
    fixture
        .gateway
        .state
        .session
        .create_view(view_id)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !fixture
            .gateway
            .state
            .session
            .snapshot_view(view_id)
            .await
            .unwrap()
            .ansi
            .contains("RECEIVED:abcdefghijklmnopqrst")
        {
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    fixture.gateway.state.session.remove_view(view_id);
    // Drain receipts behind the single outstanding frame. No later frame may pass it.
    loop {
        match tokio::time::timeout(Duration::from_millis(50), socket.next()).await {
            Ok(Some(Ok(tungstenite::Message::Text(text)))) => {
                let value: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(value["type"], "frame");
            }
            Err(_) => break,
            other => panic!("unexpected socket result: {other:?}"),
        }
    }
    put(&mut socket, json!({"type":"ack"})).await;
    if !frame["ansi"]
        .as_str()
        .unwrap()
        .contains("RECEIVED:abcdefghijklmnopqrst")
    {
        until(&mut socket, |value| {
            value["type"] == "frame"
                && value["ansi"]
                    .as_str()
                    .unwrap()
                    .contains("RECEIVED:abcdefghijklmnopqrst")
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounds_peer_count_and_websocket_message_size() {
    let fixture = Fixture::new(false).await;
    let origin = format!("http://{}", fixture.address);
    let mut peers = Vec::new();
    for _ in 0..8 {
        peers.push(fixture.socket(&origin).await.unwrap());
    }
    let error = fixture.socket(&origin).await.unwrap_err();
    assert!(
        matches!(error,tungstenite::Error::Http(response) if response.status() == StatusCode::TOO_MANY_REQUESTS)
    );
    drop(peers);
    let messages = Fixture::new(false).await;
    let mut socket = messages
        .socket(&format!("http://{}", messages.address))
        .await
        .unwrap();
    put(&mut socket, json!({"type":"attach","token":SECRET})).await;
    // Leave the first frame unacknowledged: PTY startup can otherwise race
    // the expected close with another legitimate output frame.
    assert_eq!(next(&mut socket).await["type"], "attached");
    assert_eq!(next(&mut socket).await["type"], "writer");
    assert_eq!(next(&mut socket).await["type"], "frame");
    socket
        .send(tungstenite::Message::Text(
            "x".repeat(MAX_MESSAGE_BYTES + 1).into(),
        ))
        .await
        .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .unwrap();
    assert!(matches!(
        reply,
        None | Some(Err(_)) | Some(Ok(tungstenite::Message::Close(_)))
    ));
}

#[test]
fn validates_limits_and_bounds_serialized_wire_bytes() {
    let defaults = Limits::default();
    defaults.validate().unwrap();
    assert!(
        Limits {
            max_peers: 0,
            ..defaults
        }
        .validate()
        .is_err()
    );
    assert!(
        Limits {
            max_columns: 513,
            ..defaults
        }
        .validate()
        .is_err()
    );
    assert!(
        Limits {
            max_rows: 257,
            ..defaults
        }
        .validate()
        .is_err()
    );
    assert!(
        Limits {
            max_input_bytes: defaults.max_message_bytes + 1,
            ..defaults
        }
        .validate()
        .is_err()
    );
    assert!(
        Limits {
            max_receipts: defaults.max_pending_inputs - 1,
            ..defaults
        }
        .validate()
        .is_err()
    );
    assert!(
        Limits {
            max_frame_bytes: usize::MAX,
            ..defaults
        }
        .validate()
        .is_err()
    );
    let value = json!({"text":"日本\n\u{0}😀"});
    let expected = value.to_string();
    let length = expected.len();
    assert_eq!(limits::serialized_size(&value, length).unwrap(), length);
    assert_eq!(limits::serialize(&value, length).unwrap(), expected);
    assert!(limits::serialized_size(&value, length - 1).is_err());
    assert!(limits::serialize(&value, length - 1).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configured_limits_apply_to_attached_peers_input_and_viewports() {
    let limits = Limits {
        max_peers: 1,
        max_pending_inputs: 1,
        max_receipts: 2,
        max_message_bytes: 512,
        max_input_bytes: 8,
        max_columns: 40,
        max_rows: 8,
        graphics_inline_bytes: 0,
        ..Limits::default()
    };
    let fixture = Fixture::with_limits(false, limits).await;
    let mut socket = fixture.attached().await;
    claim(&mut socket).await;
    let id = Uuid::new_v4();
    put(
        &mut socket,
        json!({"type":"input","id":id,"seq":1,"text":"123456789"}),
    )
    .await;
    assert_eq!(status(&mut socket, id, true).await["status"], "rejected");
    let accepted = Uuid::new_v4();
    put(
        &mut socket,
        json!({"type":"input","id":accepted,"seq":2,"text":"ok"}),
    )
    .await;
    assert_eq!(
        status(&mut socket, accepted, true).await["status"],
        "written"
    );
    enter(&mut socket, 3).await;
    until(&mut socket, |value| {
        value["type"] == "frame" && value["ansi"].as_str().unwrap().contains("RECEIVED:ok")
    })
    .await;
    assert_eq!(fixture.gateway.state.receipt(id), ReceiptStatus::Unknown);
    assert_eq!(
        fixture.gateway.state.access.lock().unwrap().receipts.len(),
        2
    );
    put(&mut socket, json!({"type":"resize","columns":41,"rows":8})).await;
    until(&mut socket, |value| {
        value["message"] == "resize limit exceeded"
    })
    .await;
    put(&mut socket, json!({"type":"resize","columns":30,"rows":6})).await;
    until(&mut socket, |value| {
        value["type"] == "frame" && value["columns"] == 30 && value["rows"] == 6
    })
    .await;
    let error = fixture
        .socket(&format!("http://{}", fixture.address))
        .await
        .unwrap_err();
    assert!(matches!(error, tungstenite::Error::Http(response)
        if response.status() == StatusCode::TOO_MANY_REQUESTS));
    socket
        .send(tungstenite::Message::Text("x".repeat(513).into()))
        .await
        .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .unwrap();
    assert!(matches!(
        reply,
        None | Some(Err(_)) | Some(Ok(tungstenite::Message::Close(_)))
    ));
}

#[tokio::test]
async fn configured_pending_input_bound_rejects_concurrent_writes() {
    let limits = Limits {
        max_pending_inputs: 1,
        ..Limits::default()
    };
    let fixture = Fixture::with_limits(false, limits).await;
    let state = &fixture.gateway.state;
    assert!(state.claim(1));
    let first = state.input(
        1,
        Uuid::new_v4(),
        BrowserInput::Text { text: "a".into() },
        true,
    );
    let second = state.input(
        1,
        Uuid::new_v4(),
        BrowserInput::Text { text: "b".into() },
        true,
    );
    assert_eq!(first, ReceiptStatus::Queued);
    assert_eq!(second, ReceiptStatus::Rejected);
}
