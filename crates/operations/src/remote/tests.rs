use super::*;
use contract::{Empty, RemoteRequest};
use serde_json::json;
use std::{collections::HashMap, process::Command, time::Duration};
use terminal_engine::SessionOptions;
use terminal_engine_remote::{
    Access, Change, Delta, Host, InputStatus, Launch, Replica, SecretKey, Server, Uuid,
};

async fn fixture(permissions: Permissions, access: Access) -> (Server, RemoteOperations) {
    let client_key = SecretKey::from_bytes(&[72; 32]);
    let mut command = Command::new("/bin/sh");
    command.args(["-c", r#"printf '\033]133;C\007ready\n'; IFS= read -r value; printf 'reply:%s\n\033]133;D;0\007' "$value"; IFS= read -r hold"#]);
    let host = Host::new(vec![Launch {
        command,
        options: {
            let mut options = SessionOptions::default();
            options.shell_integration = false;
            options
        },
        history: Some(Default::default()),
    }])
    .unwrap();
    let server = Server::bind(
        Network::direct(SecretKey::from_bytes(&[71; 32])),
        host,
        HashMap::from([(client_key.public(), access)]),
        None,
    )
    .await
    .unwrap();
    let operations =
        RemoteOperations::connect(Network::direct(client_key), server.addr(), permissions)
            .await
            .unwrap();
    (server, operations)
}

async fn call(operations: &RemoteOperations, tool: &str, arguments: Value) -> Response {
    let value = operations
        .call(Surface::Cli, tool, arguments, CancellationToken::new())
        .await
        .unwrap();
    serde_json::from_value(value).unwrap()
}

async fn attach(operations: &RemoteOperations) {
    let Response::Sessions(sessions) = call(operations, "list", json!({})).await else {
        panic!("sessions response")
    };
    call(operations, "attach", json!({"session":sessions[0]})).await;
}

#[tokio::test]
async fn projected_and_typed_remote_calls_keep_authority_separate() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (server, operations) = fixture(Permissions::read_only(), Access::ALL).await;
        attach(&operations).await;
        for surface in [Surface::Rust, Surface::Cli, Surface::Mcp] {
            for (tool, arguments) in [
                ("claim", json!({})),
                ("send", json!({"id":Uuid::new_v4(),"text":"unwanted\\n"})),
                ("resize", json!({"columns":90,"rows":30})),
                ("history", json!({})),
                ("checkpoint", json!({})),
                ("semantic_snapshot", json!({})),
                ("semantic_watch", json!({})),
            ] {
                let error = operations
                    .call(surface.clone(), tool, arguments, CancellationToken::new())
                    .await
                    .unwrap_err();
                assert_eq!(error.code, "permission_denied", "{tool}: {error}");
            }
        }
        let error = operations
            .execute(
                RemoteRequest::Claim { request: Empty {} },
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "permission_denied");
        assert!(matches!(
            call(&operations, "sync", json!({})).await,
            Response::Update(_)
        ));
        operations.close().await;
        server.shutdown().await;

        // Local grants cannot override the host's independently configured ACL.
        let (server, operations) = fixture(Permissions::all(), Access::READ_ONLY).await;
        attach(&operations).await;
        for tool in [
            "claim",
            "history",
            "checkpoint",
            "semantic_snapshot",
            "semantic_watch",
        ] {
            assert!(
                operations
                    .call(Surface::Cli, tool, json!({}), CancellationToken::new())
                    .await
                    .is_err()
            );
        }
        assert!(matches!(
            call(&operations, "sync", json!({})).await,
            Response::Update(_)
        ));
        operations.close().await;
        server.shutdown().await;
    })
    .await
    .expect("bounded real remote operations");
}

#[tokio::test]
async fn remote_operations_exchange_ordered_updates_receipts_and_history() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (server, operations) = fixture(Permissions::all(), Access::ALL).await;
        attach(&operations).await;
        let Response::Update(initial) = call(&operations, "sync", json!({})).await else {
            panic!("initial update")
        };
        assert!(matches!(&initial.change, Change::Full(_)));
        let mut replica = Replica::new();
        replica.apply(initial).unwrap();
        call(&operations, "claim", json!({})).await;
        call(&operations, "resize", json!({"columns":91,"rows":31})).await;
        let id = Uuid::new_v4();
        let first = call(&operations, "send", json!({"id":id,"text":"hello\n"})).await;
        let duplicate = call(&operations, "send", json!({"id":id,"text":"hello\n"})).await;
        let receipt = call(&operations, "receipt", json!({"id":id})).await;
        let receipt_of = |response| match response {
            Response::Input(InputStatus::Accepted { receipt, .. }) => receipt,
            other => panic!("expected accepted input, got {other:?}"),
        };
        let accepted = serde_json::to_value(receipt_of(first)).unwrap();
        assert_eq!(
            accepted,
            serde_json::to_value(receipt_of(duplicate)).unwrap()
        );
        assert_eq!(accepted, serde_json::to_value(receipt_of(receipt)).unwrap());
        assert!(matches!(
            call(&operations, "receipt", json!({"id":Uuid::new_v4()})).await,
            Response::Input(InputStatus::Unknown)
        ));

        let mut output = Vec::new();
        let mut resized = false;
        loop {
            let Response::Update(update) = call(
                &operations,
                "watch",
                json!({"since":replica.cursor().unwrap()}),
            )
            .await
            else {
                panic!("watch update")
            };
            if let Change::Delta(events) = &update.change {
                for event in events {
                    match event {
                        Delta::Output(bytes) => output.extend_from_slice(bytes),
                        Delta::Resize {
                            columns: 91,
                            rows: 31,
                            ..
                        } => resized = true,
                        _ => {}
                    }
                }
            }
            replica.apply(update).unwrap();
            if resized && String::from_utf8_lossy(&output).contains("reply:hello") {
                let Response::History(history) =
                    call(&operations, "history", json!({"limit":10})).await
                else {
                    panic!("history response")
                };
                if history.entries.iter().any(|entry| {
                    entry
                        .output
                        .text()
                        .is_some_and(|text| text.contains("reply:hello"))
                }) {
                    break;
                }
            }
        }
        assert!(matches!(
            call(&operations, "checkpoint", json!({})).await,
            Response::Checkpoint(_)
        ));
        call(&operations, "release", json!({})).await;
        assert!(
            operations
                .call(
                    Surface::Cli,
                    "send",
                    json!({"id":Uuid::new_v4(),"text":"not-owned\n"}),
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
        operations.close().await;
        server.shutdown().await;
    })
    .await
    .expect("bounded remote update flow");
}

#[tokio::test]
async fn semantic_operation_payloads_are_typed_host_evidence() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (server, operations) = fixture(Permissions::all(), Access::ALL).await;
        attach(&operations).await;
        let value = operations
            .call(
                Surface::Cli,
                "semantic_snapshot",
                json!({}),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let typed: contract::SemanticResult = serde_json::from_value(value).unwrap();
        assert!(typed.semantic_update.snapshot.is_some());
        assert!(!typed.semantic_update.snapshot.unwrap().intelligence.replay);
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let error = operations
            .execute(
                RemoteRequest::SemanticWatch {
                    request: contract::SemanticWatch {
                        since: Some(typed.semantic_update.cursor),
                    },
                },
                cancelled,
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "cancelled");
        operations.close().await;
        server.shutdown().await;
    })
    .await
    .expect("bounded semantic operation contract");
}
