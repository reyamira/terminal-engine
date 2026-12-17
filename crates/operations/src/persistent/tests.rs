use super::*;
use super::{
    framing::{SUCCESS_FRAME_OVERHEAD, response_frame},
    state::Attached,
    transport::{read_requests, write_reply},
};
use crate::Permissions;
use serde_json::Value;
use std::{future::Future, task::Poll, time::Duration};
use terminal_engine::attachment::Attachment;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader, duplex},
    sync::mpsc,
};

fn state() -> (State, Attachment) {
    let id = serde_json::from_value(json!("00000000-0000-0000-0000-000000000001")).unwrap();
    let mut state = State::default();
    state.attachments.insert(id, json!({"text":"initial"}));
    let attached = state.attachments.attach(id).unwrap();
    (state, attached)
}

async fn assert_pending(future: std::pin::Pin<&mut impl Future>) {
    let mut future = future;
    std::future::poll_fn(|context| {
        assert!(future.as_mut().poll(context).is_pending());
        Poll::Ready(())
    })
    .await;
}

#[test]
fn retained_updates_fall_back_to_a_frame_sized_full_snapshot() {
    let (mut state, attached) = state();
    let cursor = state.attachments.cursor(&attached).unwrap();
    for index in 0..60 {
        state
            .publish(
                attached.session_id(),
                &json!({"text":format!("{index:02}{}", "x".repeat(20 * 1024))}),
            )
            .unwrap();
    }
    let result = state.sync(&attached, Some(cursor)).unwrap();
    assert_eq!(result["kind"], "full");
    assert_eq!(
        &result["state"],
        state.attachments.state(attached.session_id()).unwrap()
    );
    let frame = response_frame(Ok(result));
    assert!(frame.len() <= local_socket::MAX_FRAME);
    let decoded: Value = serde_json::from_slice(&frame).unwrap();
    let cursor = serde_json::from_value(decoded["result"]["cursor"].clone()).unwrap();
    assert_eq!(
        state.sync(&attached, Some(cursor)).unwrap()["updates"],
        json!([])
    );
}

#[test]
fn oversized_full_sync_returns_an_error_without_a_cursor() {
    let (mut state, attached) = state();
    state
        .publish(
            attached.session_id(),
            &json!({"text":"x".repeat(local_socket::MAX_FRAME)}),
        )
        .unwrap();
    let frame = response_frame(state.sync(&attached, None));
    assert!(frame.len() <= local_socket::MAX_FRAME);
    let response: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["code"], "response_too_large");
    assert!(response.get("result").is_none());
}

#[test]
fn response_limit_includes_envelope_newline_and_error_messages() {
    let text = "x".repeat(local_socket::MAX_FRAME - SUCCESS_FRAME_OVERHEAD - 2);
    let frame = response_frame(Ok(json!(text)));
    assert_eq!(frame.len(), local_socket::MAX_FRAME);
    let over = response_frame(Ok(json!(format!("{text}x"))));
    let error: Value = serde_json::from_slice(&over).unwrap();
    assert_eq!(error["error"]["code"], "response_too_large");
    let over = response_frame(Err(failure(
        "invalid_input",
        "x".repeat(local_socket::MAX_FRAME),
    )));
    let error: Value = serde_json::from_slice(&over).unwrap();
    assert_eq!(error["error"]["code"], "response_too_large");
    assert!(over.len() <= local_socket::MAX_FRAME);
}

#[tokio::test]
async fn cancellation_releases_a_stalled_writer_without_corrupting_its_reply() {
    let (mut state, handle) = state();
    let lease = state.attachments.claim_writer(&handle).unwrap();
    let host = Host {
        client: Client::new(Permissions::read_only()).unwrap(),
        state: Mutex::new(state),
    };
    let mut attached = Some(Attached {
        handle,
        writer: Some(lease),
    });
    let (mut writer, mut reader) = duplex(32);
    let cancellation = CancellationToken::new();
    let shutdown = CancellationToken::new();
    let frame = response_frame(Ok(json!({"receipt":"r".repeat(128)})));
    let reply = write_reply(
        &mut writer,
        &frame,
        &cancellation,
        &shutdown,
        Duration::from_secs(1),
        host.disconnect(&mut attached),
    );
    tokio::pin!(reply);
    assert_pending(reply.as_mut()).await;
    cancellation.cancel();
    assert_pending(reply.as_mut()).await;
    {
        let mut state = host.state.lock().await;
        assert!(state.attachments.validate_writer(&lease).is_err());
        let replacement = state.attachments.attach(handle.session_id()).unwrap();
        state.attachments.claim_writer(&replacement).unwrap();
    }
    let mut received = vec![0; frame.len()];
    let (sent, received_result) = tokio::join!(reply, reader.read_exact(&mut received));
    assert!(sent);
    received_result.unwrap();
    assert_eq!(received, frame);
}

#[tokio::test]
async fn an_unread_reply_has_a_finite_deadline() {
    let (mut writer, _reader) = duplex(1);
    assert!(
        !write_reply(
            &mut writer,
            b"a reply that cannot fit",
            &CancellationToken::new(),
            &CancellationToken::new(),
            Duration::from_millis(10),
            async {},
        )
        .await
    );
}

#[tokio::test]
async fn incomplete_request_lines_expire_without_holding_queue_bytes() {
    let (mut source, reader) = duplex(32);
    let (sender, mut receiver) = mpsc::channel(16);
    let budget = Arc::new(Semaphore::new(64));
    let cancellation = CancellationToken::new();
    let requests = read_requests(
        BufReader::new(reader),
        sender,
        budget.clone(),
        cancellation.clone(),
        Duration::from_millis(10),
    );
    tokio::pin!(requests);
    assert_pending(requests.as_mut()).await;
    assert!(!cancellation.is_cancelled());
    source.write_all(b"{").await.unwrap();
    requests.await;
    assert!(cancellation.is_cancelled());
    assert!(receiver.recv().await.is_none());
    assert_eq!(budget.available_permits(), 64);
}

#[tokio::test]
async fn request_byte_budget_is_shared_and_returns_permits_on_disconnect() {
    let budget = Arc::new(Semaphore::new(100));
    let (mut source, reader) = duplex(256);
    let (sender, mut receiver) = mpsc::channel(16);
    let first = tokio::spawn(read_requests(
        BufReader::new(reader),
        sender,
        budget.clone(),
        CancellationToken::new(),
        Duration::from_secs(1),
    ));
    source
        .write_all(b"1234567890\n".repeat(5).as_slice())
        .await
        .unwrap();
    let mut active = Vec::new();
    for _ in 0..5 {
        active.push(receiver.recv().await.unwrap());
    }
    source.shutdown().await.unwrap();
    first.await.unwrap();
    assert_eq!(budget.available_permits(), 45);

    let (mut source, reader) = duplex(256);
    let (sender, receiver) = mpsc::channel(16);
    let cancellation = CancellationToken::new();
    let second = tokio::spawn(read_requests(
        BufReader::new(reader),
        sender,
        budget.clone(),
        cancellation.clone(),
        Duration::from_secs(1),
    ));
    source
        .write_all(b"1234567890\n".repeat(5).as_slice())
        .await
        .unwrap();
    second.await.unwrap();
    assert!(cancellation.is_cancelled());
    assert_eq!(receiver.len(), 4);
    assert_eq!(budget.available_permits(), 1);
    drop(active);
    drop(receiver);
    assert_eq!(budget.available_permits(), 100);
}

#[tokio::test]
async fn request_count_overload_cancels_instead_of_blocking_eof_detection() {
    let (mut source, reader) = duplex(256);
    let (sender, receiver) = mpsc::channel(16);
    let budget = Arc::new(Semaphore::new(1024));
    let cancellation = CancellationToken::new();
    let requests = tokio::spawn(read_requests(
        BufReader::new(reader),
        sender,
        budget.clone(),
        cancellation.clone(),
        Duration::from_secs(1),
    ));
    source
        .write_all(b"{}\n".repeat(17).as_slice())
        .await
        .unwrap();
    requests.await.unwrap();
    assert!(cancellation.is_cancelled());
    assert_eq!(receiver.len(), 16);
    drop(receiver);
    assert_eq!(budget.available_permits(), 1024);
}

#[test]
fn socket_discovery_stays_separate_and_drives_cli_validation() {
    let registry = contract::SocketContract::registry();
    for surface in [
        opcon::Surface::Cli,
        opcon::Surface::Mcp,
        opcon::Surface::Rust,
    ] {
        assert_eq!(registry.operations(surface.clone()), json!([]));
        assert!(
            crate::contract::TerminalContract::prepare(
                surface,
                "attach",
                json!({"session":"latest"})
            )
            .is_err()
        );
    }
    assert!(
        contract::SocketContract::prepare(
            contract::surface(),
            "claim",
            json!({"session":"latest"})
        )
        .is_err()
    );
    assert!(contract::SocketContract::prepare(contract::surface(), "claim", Value::Null).is_err());
    assert!(contract::SocketContract::prepare(contract::surface(), "claim", json!({})).is_ok());
    assert!(
        contract::SocketContract::prepare(
            contract::surface(),
            "sync",
            json!({"cursor":{"sequence":1}})
        )
        .is_err()
    );
    #[cfg(feature = "cli")]
    {
        let cli = opcon::clap::Cli::from_metadata(
            registry.operations(contract::surface()),
            registry.tools(contract::surface()),
        )
        .unwrap();
        let matches = clap::Command::new("socket")
            .subcommands(cli.commands())
            .try_get_matches_from([
                "socket",
                "attach",
                "--session",
                "00000000-0000-0000-0000-000000000001",
            ])
            .unwrap();
        let call = cli.parse(&matches).unwrap();
        assert!(matches!(
            contract::SocketContract::prepare(contract::surface(), &call.tool, call.arguments)
                .unwrap(),
            contract::SocketRequest::Attach { .. }
        ));
    }
}

#[tokio::test]
async fn socket_validation_precedes_connection_side_effects() {
    let host = Host {
        client: Client::new(Permissions::read_only()).unwrap(),
        state: Mutex::new(State::default()),
    };
    let mut attached = None;
    for (frame, code) in [
        ("{", "invalid_input"),
        (r#"{"tool":"claim","extra":true}"#, "invalid_input"),
        (
            r#"{"tool":"claim","arguments":{"extra":true}}"#,
            "invalid_input",
        ),
        (r#"{"tool":"unknown"}"#, "invalid_tool"),
        (r#"{"tool":"claim"}"#, "not_attached"),
    ] {
        let error = host
            .dispatch(
                &mut attached,
                frame.as_bytes().to_vec(),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, code);
        assert!(attached.is_none());
    }
}
