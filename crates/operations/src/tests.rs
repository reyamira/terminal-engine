use super::*;
#[cfg(feature = "cli")]
use contract::{TerminalContract, TerminalRequest};
use serde_json::json;

#[cfg(feature = "cli")]
#[test]
fn projections_remain_independent() {
    let registry = TerminalContract::registry();
    let cli = opcon::clap::Cli::new(registry).unwrap();
    let matches = clap::Command::new("terminal")
        .subcommands(cli.commands())
        .try_get_matches_from([
            "terminal",
            "spawn",
            "--executable",
            "/bin/sh",
            "--args",
            "[\"-c\",\"printf ready\"]",
        ])
        .unwrap();
    let invocation = cli.parse(&matches).unwrap();
    assert_eq!(invocation.arguments["executable"], "/bin/sh");
    let TerminalRequest::Spawn { request } =
        TerminalContract::prepare(Surface::Cli, &invocation.tool, invocation.arguments).unwrap()
    else {
        panic!("spawn variant")
    };
    assert_eq!(request.program, "/bin/sh");
    assert_eq!(request.args, ["-c", "printf ready"]);
    assert!(
        TerminalContract::prepare(Surface::Cli, "spawn", json!({"program":"/bin/sh"})).is_err()
    );
    assert!(
        TerminalContract::prepare(Surface::Mcp, "spawn", json!({"executable":"/bin/sh"})).is_err()
    );
    assert!(TerminalContract::prepare(Surface::Mcp, "observe", json!({"id":"latest"})).is_ok());
    assert!(
        TerminalContract::prepare(Surface::Mcp, "observe", json!({"session":"latest"})).is_err()
    );
    assert!(TerminalContract::prepare(Surface::Cli, "observe", json!({"id":"latest"})).is_err());
    assert!(
        TerminalContract::prepare(Surface::Rust, "observe", json!({"session_id":"latest"})).is_ok()
    );
    let mcp = registry.tools(Surface::Mcp);
    let observe = mcp
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "observe")
        .unwrap();
    assert!(observe["inputSchema"]["properties"].get("id").is_some());
    assert!(
        observe["inputSchema"]["properties"]
            .get("session")
            .is_none()
    );
}

#[tokio::test]
async fn authority_is_independent_of_surface() {
    let client = Client::new(Permissions::read_only()).unwrap();
    for (surface, arguments) in [
        (Surface::Rust, json!({"program":"/bin/sh"})),
        (Surface::Mcp, json!({"program":"/bin/sh"})),
        (Surface::Cli, json!({"executable":"/bin/sh"})),
    ] {
        let error = client
            .call(surface, "spawn", arguments, CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.code, "permission_denied");
    }
    let error = client
        .call(
            Surface::Rust,
            "observe",
            json!({}),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "missing_session");
    let spawn_only = Client::new(Permissions::read_only().allow("spawn").unwrap()).unwrap();
    spawn_only
        .call(
            Surface::Rust,
            "spawn",
            json!({"program":"/bin/sh","args":["-c","read value"]}),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    for operation in ["send", "interact", "resize", "terminate"] {
        let arguments = match operation {
            "send" => json!({"text":"exit\n"}),
            "interact" => json!({"actions":[{"kind":"send","text":"exit\n"}]}),
            "resize" => json!({"columns":90,"rows":30}),
            _ => json!({}),
        };
        let error = spawn_only
            .call(
                Surface::Rust,
                operation,
                arguments,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "permission_denied");
    }
}

#[tokio::test]
async fn workflow_authority_checks_each_input_action_before_submission() {
    for (workflow, send) in [(true, false), (true, true), (false, true)] {
        let mut permissions = Permissions::read_only().allow("spawn").unwrap();
        if workflow {
            permissions = permissions.allow("workflow").unwrap();
        }
        if send {
            permissions = permissions.allow("send").unwrap();
        }
        let client = Client::new(permissions).unwrap();
        let call =
            |tool, arguments| client.call(Surface::Rust, tool, arguments, CancellationToken::new());
        let spawned = call(
            "spawn",
            json!({"program":"/bin/sh","args":["-c","stty -echo; printf ready; cat >/dev/null"]}),
        )
        .await
        .unwrap();
        let id = &spawned["session"]["id"];
        call(
            "wait",
            json!({"condition":{"visible_text":"ready"},"timeout_ms":2000}),
        )
        .await
        .unwrap();
        for action in [
            json!({"type":"capture"}),
            json!({"type":"input","bytes":[120],"guard":{}}),
            json!({"type":"input_from","bytes":[121],"step":"observation"}),
        ] {
            let has_input = action["type"] != "capture";
            let steps = if action["type"] == "input_from" {
                json!([
                    {"id":"observation","session":id,"action":{"type":"capture"}},
                    {"id":"action","session":id,"action":action}
                ])
            } else {
                json!([{"id":"action","session":id,"action":action}])
            };
            let result = call("workflow", json!({"steps":steps})).await;
            if workflow && (!has_input || send) {
                let result = result.unwrap();
                assert_eq!(result["status"], "succeeded", "{result}");
                if has_input {
                    assert_eq!(
                        result["steps"].as_array().unwrap().last().unwrap()["result"]["bytes"],
                        1
                    );
                }
            } else {
                assert_eq!(result.unwrap_err().code, "permission_denied");
            }
        }
        let diagnostics = call("diagnostics", json!({})).await.unwrap();
        assert_eq!(
            diagnostics["pty"]["accepted_input_bytes"],
            if workflow && send { 2 } else { 0 },
            "{diagnostics}"
        );
    }
}

#[tokio::test]
async fn real_sessions_keep_serving_during_wait_and_cancel() {
    let client = Client::new(Permissions::all()).unwrap();
    let call = |tool: &'static str, arguments| {
        let client = client.clone();
        async move {
            client
                .call(Surface::Rust, tool, arguments, CancellationToken::new())
                .await
        }
    };
    let spawned = call("spawn", json!({"program":"/bin/sh", "args":["-c","read value; printf 'answer:%s\\n' \"$value\"; read hold"]})).await.unwrap();
    let id = spawned["session"]["id"].as_str().unwrap().to_owned();
    let cancellation = CancellationToken::new();
    let waiter = client.call(
        Surface::Rust,
        "wait",
        json!({"condition":{"visible_text":"never-produced"},"timeout_ms":30_000}),
        cancellation.clone(),
    );
    let mut waiter = std::pin::pin!(waiter);
    // Queue the wait before the resize, without a scheduling race or a sleep.
    std::future::poll_fn(|context| {
        assert!(Future::poll(waiter.as_mut(), context).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    // A concurrent real operation must complete while that unmatched wait exists.
    let resized = call("resize", json!({"columns":91,"rows":31}))
        .await
        .unwrap();
    assert_eq!(resized["session"]["columns"], 91);
    assert_eq!(resized["session"]["rows"], 31);
    cancellation.cancel();
    let error = waiter.await.unwrap_err();
    assert_eq!(error.code, "cancelled");
    call("send", json!({"text":"hello\n"})).await.unwrap();
    let matched = call(
        "wait",
        json!({"condition":{"visible_text":"answer:hello"},"timeout_ms":2000}),
    )
    .await
    .unwrap();
    assert!(
        matched["visible_text"]
            .as_str()
            .unwrap()
            .contains("answer:hello")
    );
    assert_eq!(matched["session"]["id"], id);
    let error = call(
        "wait",
        json!({"condition":{"visible_text":"never-produced"},"timeout_ms":1}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "timed_out");
    call("send", json!({"text":"done\n"})).await.unwrap();
    let exited = call("wait", json!({"condition":"exited","timeout_ms":2000}))
        .await
        .unwrap();
    assert_eq!(exited["session"]["alive"], false);
    assert_eq!(exited["session"]["exit_code"], 0);
    assert_eq!(exited["output_drained"], true);
    let removed = call("terminate", json!({})).await.unwrap();
    assert_eq!(removed["session_id"], id);
    let error = call("observe", json!({"session_id":id})).await.unwrap_err();
    assert_eq!(error.code, "missing_session");
}

#[tokio::test]
async fn cancelling_accepted_interaction_retains_receipts() {
    let client = Client::new(Permissions::all()).unwrap();
    let spawned = client.call(
        Surface::Rust,
        "spawn",
        json!({"program":"/bin/sh","args":["-c","read value; printf accepted-input; read hold"]}),
        CancellationToken::new(),
    ).await.unwrap();
    let cancellation = CancellationToken::new();
    let input = cancellation.clone();
    let owner = client.clone();
    let interaction = tokio::spawn(async move {
        owner.call(Surface::Rust, "interact", json!({
            "actions":[{"kind":"send","text":"payload\n"},{"kind":"expect","condition":{"visible_text":"never-produced"}}]
        }), input).await
    });
    client
        .call(
            Surface::Rust,
            "wait",
            json!({
                "condition":{"visible_text":"accepted-input"},"timeout_ms":2000
            }),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    cancellation.cancel();
    let result = interaction.await.unwrap().unwrap();
    assert_eq!(result["failure"]["code"], "cancelled");
    assert_eq!(
        result["receipts"][0]["session_id"],
        spawned["session"]["id"]
    );
    client
        .call(
            Surface::Rust,
            "delivery",
            json!({
                "receipt":result["receipts"][0]
            }),
            CancellationToken::new(),
        )
        .await
        .unwrap();
}
