use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

struct Process {
    child: Child,
    input: Option<ChildStdin>,
    output: mpsc::Receiver<Value>,
}

impl Process {
    fn new(arguments: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_terminal-engine-operations"))
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap();
                let value = serde_json::from_str(&line).expect("JSON-only stdout");
                if sender.send(value).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            output,
        }
    }

    fn send(&mut self, value: Value) {
        self.line(value);
    }

    fn line(&mut self, line: impl std::fmt::Display) {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{line}").unwrap();
        input.flush().unwrap();
    }

    fn read(&self) -> Value {
        self.output
            .recv_timeout(Duration::from_secs(3))
            .expect("bounded process response")
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.send(json!({"tool":tool,"arguments":arguments}));
        let result = self.read();
        assert_eq!(result["ok"], true, "{result}");
        result["result"].clone()
    }

    #[cfg(feature = "mcp")]
    fn initialize(&mut self) {
        self.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"operations-check","version":"1"}
        }}));
        let result = self.read();
        assert_eq!(result["id"], 1);
        assert!(result.get("error").is_none(), "{result}");
        self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    }

    #[cfg(feature = "mcp")]
    fn rpc(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let result = self.read();
        assert_eq!(result["id"], id, "{result}");
        assert!(result.get("error").is_none(), "{result}");
        result["result"].clone()
    }

    #[cfg(feature = "mcp")]
    fn tool(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        let result = self.rpc(id, "tools/call", json!({"name":name,"arguments":arguments}));
        assert_ne!(result["isError"], true, "{result}");
        result["structuredContent"].clone()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn cli_batch_runs_all_six_operations() {
    let mut process = Process::new(&["--allow-control", "batch"]);
    let spawned = process.call("spawn", json!({"executable":"/bin/sh","args":["-c","read value; printf 'cli:%s\\n' \"$value\"; read hold"]}));
    let id = spawned["session"]["id"].clone();
    process.call("send", json!({"text":"ready\n"}));
    let matched = process.call(
        "wait",
        json!({"condition":{"visible_text":"cli:ready"},"timeout_ms":2000}),
    );
    assert!(
        matched["visible_text"]
            .as_str()
            .unwrap()
            .contains("cli:ready")
    );
    let resized = process.call("resize", json!({"session":id,"columns":92,"rows":32}));
    assert_eq!(resized["session"]["columns"], 92);
    let observed = process.call("observe", json!({}));
    assert_eq!(observed["session"]["rows"], 32);
    let terminated = process.call("terminate", json!({}));
    assert_eq!(terminated["session_id"], id);
    #[cfg(target_os = "linux")]
    assert!(
        !std::path::Path::new(&format!(
            "/proc/{}",
            spawned["session"]["pid"].as_u64().unwrap()
        ))
        .exists()
    );
    drop(process.input.take());
    assert!(process.child.wait().unwrap().success());
}

#[test]
fn cli_repl_preserves_sessions_and_closes_them_on_quit() {
    let mut process = Process::new(&["--allow-control", "repl"]);
    process.line("spawn --executable /bin/sh --args '[\"-c\",\"printf repl-ready; read hold\"]'");
    let spawned = process.read();
    assert_eq!(spawned["ok"], true, "{spawned}");
    let id = spawned["result"]["session"]["id"].clone();
    process.line("wait --condition '{\"visible_text\":\"repl-ready\"}' --timeout-ms 2000");
    let matched = process.read();
    assert_eq!(matched["ok"], true, "{matched}");
    assert!(
        matched["result"]["visible_text"]
            .as_str()
            .unwrap()
            .contains("repl-ready")
    );
    process.line("observe");
    let observed = process.read();
    assert_eq!(observed["result"]["session"]["id"], id);
    process.line("quit");
    drop(process.input.take());
    assert!(matches!(
        process.output.recv_timeout(Duration::from_secs(3)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    assert!(process.child.wait().unwrap().success());
    #[cfg(target_os = "linux")]
    assert!(
        !std::path::Path::new(&format!(
            "/proc/{}",
            spawned["result"]["session"]["pid"].as_u64().unwrap()
        ))
        .exists()
    );
}

#[test]
fn cli_enforces_host_permissions() {
    let mut cli = Process::new(&["batch"]);
    cli.send(json!({"tool":"spawn","arguments":{"executable":"/bin/sh"}}));
    assert_eq!(cli.read()["error"]["code"], "permission_denied");
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_enforces_host_permissions() {
    let mut mcp = Process::new(&["mcp"]);
    mcp.initialize();
    let result = mcp.rpc(
        2,
        "tools/call",
        json!({"name":"spawn","arguments":{"program":"/bin/sh"}}),
    );
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["code"], "permission_denied");
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_stdio_runs_operations_and_cancels_wait() {
    let mut process = Process::new(&["--allow-control", "mcp"]);
    process.initialize();
    let tools = process.rpc(2, "tools/list", json!({}));
    let observe = tools["tools"]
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
    let spawned = process.tool(3, "spawn", json!({"program":"/bin/sh","args":["-c","read value; printf 'mcp:%s\\n' \"$value\"; read hold"]}));
    let id = spawned["session"]["id"].clone();
    let captured = process.tool(
        90,
        "capture",
        json!({"id":id,"condition":{"geometry":{"columns":80,"rows":24}},"timeout_ms":2000}),
    );
    assert_eq!(captured["status"], "matched");
    assert_eq!(captured["snapshot"]["session"]["id"], id);
    assert_eq!(captured["evidence"]["condition_matched"], true);
    assert_eq!(captured["evidence"]["input_delivery"], Value::Null);
    process.send(
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"wait","arguments":{
            "id":id,"condition":{"visible_text":"never-produced"},"timeout_ms":30_000
        }}}),
    );
    let resized = process.tool(5, "resize", json!({"id":id,"columns":93,"rows":33}));
    assert_eq!(resized["session"]["columns"], 93);
    process.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":4,"reason":"focused check"}}));
    // rmcp may finish or suppress the cancelled response. Accept neither as a later request's response.
    process.send(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"observe","arguments":{"id":id}}}));
    loop {
        let response = process.read();
        if response["id"] == 4 {
            if let Some(code) = response.pointer("/result/structuredContent/code") {
                assert_eq!(code, "cancelled");
            }
            continue;
        }
        assert_eq!(response["id"], 6, "{response}");
        assert_eq!(
            response["result"]["structuredContent"]["session"]["rows"],
            33
        );
        break;
    }
    process.tool(7, "send", json!({"id":id,"text":"ready\n"}));
    let matched = process.tool(
        8,
        "wait",
        json!({"id":id,"condition":{"visible_text":"mcp:ready"},"timeout_ms":2000}),
    );
    assert!(
        matched["visible_text"]
            .as_str()
            .unwrap()
            .contains("mcp:ready")
    );
    let terminated = process.tool(9, "terminate", json!({"id":id}));
    assert_eq!(terminated["session_id"], id);
}

#[cfg(all(feature = "persistent", unix))]
#[test]
fn socket_schema_is_explicit_and_connect_help_uses_its_projection() {
    let output = Command::new(env!("CARGO_BIN_EXE_terminal-engine-operations"))
        .args(["schema", "--surface", "socket"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let tools: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        tools
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "attach")
    );
    let output = Command::new(env!("CARGO_BIN_EXE_terminal-engine-operations"))
        .args(["connect", "--socket", "/unused/private/host.sock", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("document_start"));
    assert!(help.contains("attach"));
}

#[test]
fn cli_pin_mismatch_prevents_mutation() {
    use terminal_engine_operations::{Surface, contract::TerminalContract};
    let mut process = Process::new(&["--allow-control", "batch"]);
    let mut pin =
        serde_json::to_value(TerminalContract::registry().identity(Surface::Cli)).unwrap();
    pin["fingerprint"] = json!("drift");
    process.send(json!({"tool":"spawn","arguments":{"executable":"/bin/sh"},"contract":pin}));
    assert_eq!(process.read()["error"]["code"], "contract_mismatch");
    process.send(json!({"tool":"observe"}));
    assert_eq!(process.read()["error"]["code"], "missing_session");
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_pins_prevent_resize_and_preserve_legacy_calls() {
    use opcon::rmcp::CONTRACT_META;
    let mut process = Process::new(&["--allow-control", "mcp"]);
    process.initialize();
    let tools = process.rpc(2, "tools/list", json!({}));
    let pin = tools["tools"][0]["_meta"][CONTRACT_META].clone();
    let spawned = process.tool(
        3,
        "spawn",
        json!({"program":"/bin/sh","args":["-c","read hold"]}),
    );
    let id = spawned["session"]["id"].clone();
    for (index, field) in ["version", "surface", "fingerprint"]
        .into_iter()
        .enumerate()
    {
        let mut wrong = pin.clone();
        wrong[field] = Value::Null;
        let result = process.rpc(
            10 + index as u64,
            "tools/call",
            json!({
                "name":"resize", "arguments":{"id":id,"columns":99,"rows":39},
                "_meta":{CONTRACT_META:wrong}
            }),
        );
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["code"], "contract_mismatch");
    }
    let result = process.rpc(
        20,
        "tools/call",
        json!({
            "name":"resize", "arguments":{"id":id,"columns":99,"rows":39},
            "_meta":{CONTRACT_META:Value::Null}
        }),
    );
    assert_eq!(result["structuredContent"]["code"], "contract_mismatch");
    let observed = process.tool(21, "observe", json!({"id":id}));
    assert_eq!(
        observed["session"]["columns"],
        spawned["session"]["columns"]
    );
    assert_eq!(observed["session"]["rows"], spawned["session"]["rows"]);
    let resized = process.rpc(
        22,
        "tools/call",
        json!({
            "name":"resize", "arguments":{"id":id,"columns":91,"rows":31},
            "_meta":{CONTRACT_META:pin}
        }),
    );
    assert_ne!(resized["isError"], true, "{resized}");
    assert_eq!(resized["structuredContent"]["session"]["columns"], 91);
    process.tool(23, "terminate", json!({"id":id}));
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_required_pin_rejects_missing_pin_before_spawn() {
    use opcon::rmcp::CONTRACT_META;
    let mut process = Process::new(&["--allow-control", "mcp", "--require-contract-pin"]);
    process.initialize();
    let result = process.rpc(
        2,
        "tools/call",
        json!({"name":"spawn","arguments":{"program":"/bin/sh"}}),
    );
    assert_eq!(result["structuredContent"]["code"], "contract_mismatch");
    let tools = process.rpc(3, "tools/list", json!({}));
    let pin = tools["tools"][0]["_meta"][CONTRACT_META].clone();
    let result = process.rpc(
        4,
        "tools/call",
        json!({
            "name":"observe", "arguments":{},
            "_meta":{CONTRACT_META:pin}
        }),
    );
    assert_eq!(result["structuredContent"]["code"], "missing_session");
}

#[test]
fn cli_workflow_returns_native_input_and_branch_results() {
    let mut process = Process::new(&["--allow-control", "batch"]);
    let spawned = process.call(
        "spawn",
        json!({"executable":"/bin/sh","args":["-c","read value; printf 'flow:%s\\n' \"$value\"; read hold"]}),
    );
    let id = &spawned["session"]["id"];
    let result = process.call("workflow", json!({"timeout_ms":2000,"steps":[
        {"id":"input","session":id,"action":{"type":"input","bytes":[111,107,10],"guard":spawned["revisions"]}},
        {"id":"wait","session":id,"dependencies":["input"],"action":{"type":"wait","condition":{"visible_text":"flow:ok"}}},
        {"id":"branch","session":id,"dependencies":["wait"],"action":{"type":"branch","condition":{"geometry":{"columns":80,"rows":24}}}},
        {"id":"taken","session":id,"when":{"step":"branch","matched":true},"action":{"type":"capture"}},
        {"id":"skipped","session":id,"when":{"step":"branch","matched":false},"action":{"type":"input","bytes":[120],"guard":{}}}
    ]}));
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(result["steps"][0]["result"]["bytes"], 3);
    assert!(result["steps"][0]["result"]["receipt"].is_object());
    assert_eq!(result["steps"][2]["result"]["matched"], true);
    assert_eq!(result["steps"][3]["status"], "succeeded");
    assert_eq!(result["steps"][4]["status"], "skipped");
    process.call("terminate", json!({}));
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_workflow_cancellation_does_not_send_dependent_input() {
    let mut process = Process::new(&["--allow-control", "mcp"]);
    process.initialize();
    let spawned = process.tool(2, "spawn", json!({"program":"/bin/sh","args":["-c","read value; printf 'flow:%s\\n' \"$value\"; read hold"]}));
    let id = &spawned["session"]["id"];
    process.send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workflow","arguments":{"steps":[
        {"id":"input","session":id,"action":{"type":"input","bytes":[111,107,10],"guard":spawned["revisions"]}},
        {"id":"wait","session":id,"dependencies":["input"],"action":{"type":"wait","condition":{"visible_text":"never-produced"}}},
        {"id":"later","session":id,"dependencies":["wait"],"action":{"type":"input","bytes":[120,10],"guard":{}}}
    ]}}}));
    process.tool(
        4,
        "wait",
        json!({"id":id,"condition":{"visible_text":"flow:ok"},"timeout_ms":2000}),
    );
    process
        .send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}));
    process.send(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"observe","arguments":{"id":id}}}));
    loop {
        let response = process.read();
        if response["id"] == 3 {
            if response["result"]["structuredContent"]["status"] == "cancelled" {
                assert_eq!(
                    response["result"]["structuredContent"]["steps"][0]["result"]["bytes"],
                    3
                );
            }
            continue;
        }
        assert_eq!(response["id"], 5, "{response}");
        assert_eq!(
            response["result"]["structuredContent"]["session"]["id"],
            *id
        );
        break;
    }
    let diagnostics = process.tool(6, "diagnostics", json!({"id":id}));
    assert_eq!(
        diagnostics["pty"]["accepted_input_bytes"], 3,
        "{diagnostics}"
    );
    process.tool(7, "terminate", json!({"id":id}));
}

#[cfg(feature = "mcp")]
#[test]
fn cli_and_mcp_workflow_authority_checks_each_input_action() {
    for mode in ["batch", "mcp"] {
        for (workflow, send) in [(true, false), (true, true), (false, true)] {
            let mut arguments = vec!["--allow", "spawn"];
            if workflow {
                arguments.extend(["--allow", "workflow"]);
            }
            if send {
                arguments.extend(["--allow", "send"]);
            }
            arguments.push(mode);
            let mut process = Process::new(&arguments);
            if mode == "mcp" {
                process.initialize();
            }
            let mut invoke = |tool: &str, arguments: Value| -> Result<Value, Value> {
                if mode == "mcp" {
                    let result =
                        process.rpc(2, "tools/call", json!({"name":tool,"arguments":arguments}));
                    if result["isError"] == true {
                        Err(result["structuredContent"].clone())
                    } else {
                        Ok(result["structuredContent"].clone())
                    }
                } else {
                    process.send(json!({"tool":tool,"arguments":arguments}));
                    let result = process.read();
                    if result["ok"] == true {
                        Ok(result["result"].clone())
                    } else {
                        Err(result["error"].clone())
                    }
                }
            };
            let program = if mode == "mcp" {
                "program"
            } else {
                "executable"
            };
            let spawned = invoke(
                "spawn",
                json!({program:"/bin/sh","args":["-c","stty -echo; printf ready; cat >/dev/null"]}),
            )
            .unwrap();
            let id = &spawned["session"]["id"];
            invoke(
                "wait",
                json!({"condition":{"visible_text":"ready"},"timeout_ms":2000}),
            )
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
                let result = invoke("workflow", json!({"steps":steps}));
                if workflow && (!has_input || send) {
                    let result = result.unwrap();
                    assert_eq!(result["status"], "succeeded", "{mode}: {result}");
                    if has_input {
                        assert_eq!(
                            result["steps"].as_array().unwrap().last().unwrap()["result"]["bytes"],
                            1
                        );
                    }
                } else {
                    assert_eq!(result.unwrap_err()["code"], "permission_denied", "{mode}");
                }
            }
            if workflow {
                let limited = invoke(
                    "workflow",
                    json!({"max_output_bytes":0,"steps":[
                        {"id":"limited","session":id,"action":{"type":"capture"}}
                    ]}),
                )
                .unwrap();
                assert_eq!(limited["status"], "failed", "{mode}: {limited}");
                assert_eq!(limited["steps"][0]["diagnostic"]["code"], "output_limit");
            }
            let diagnostics = invoke("diagnostics", json!({})).unwrap();
            assert_eq!(
                diagnostics["pty"]["accepted_input_bytes"],
                if workflow && send { 2 } else { 0 },
                "{mode}: {diagnostics}"
            );
        }
    }
}

#[test]
fn cli_host_policies_apply_to_spawn_and_reports() {
    let mut process = Process::new(&[
        "--allow",
        "spawn",
        "--allow",
        "send",
        "--pending-limit",
        "2",
        "--owner-policy",
        r#"{"mailbox_capacity":3,"requests_per_turn":1}"#,
        "--launch-policy",
        r#"{"terminal":{"semantic_capture":"disabled","reply_policy":"host_managed","title_report_enabled":false},"intelligence_retention":{"command_capacity":3}}"#,
        "batch",
    ]);
    let report = process.call("effective_config", json!({}));
    assert_eq!(report["operations"]["pending_limit"], 2);
    assert_eq!(report["owner"]["mailbox_capacity"], 3);
    assert!(report["session"].is_null());
    process.call(
        "spawn",
        json!({"executable":"/bin/sh","args":["-c","read hold"]}),
    );
    let report = process.call("effective_config", json!({"session":"latest"}));
    assert_eq!(
        report["session"]["terminal"]["reply_policy"],
        "host_managed"
    );
    assert_eq!(
        report["session"]["terminal"]["semantic_capture"],
        "disabled"
    );
    assert_eq!(report["session"]["terminal"]["title_report_enabled"], false);
    assert_eq!(
        report["session"]["intelligence_retention"]["command_capacity"],
        3
    );
    let reply = process.call("submit_reply", json!({"bytes":[10]}));
    assert_eq!(reply["submitted_bytes"], 1);
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_effective_policy_report_preserves_reply_authority() {
    let mut process = Process::new(&[
        "--launch-policy",
        r#"{"terminal":{"reply_policy":"host_managed"}}"#,
        "--pending-limit",
        "3",
        "mcp",
    ]);
    process.initialize();
    let report = process.tool(2, "effective_config", json!({}));
    assert_eq!(report["operations"]["pending_limit"], 3);
    assert_eq!(
        report["operations"]["launch"]["terminal"]["reply_policy"],
        "host_managed"
    );
    let reply = process.rpc(
        3,
        "tools/call",
        json!({"name":"submit_reply","arguments":{"bytes":[10]}}),
    );
    assert_eq!(reply["isError"], true);
    assert_eq!(reply["structuredContent"]["code"], "permission_denied");
}
