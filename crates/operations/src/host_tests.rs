use super::*;
use contract::{Failure, Observe, Snapshot, TerminalRequest};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
};
use terminal_engine::{HostTransport, PtySize, Scheduler, Session, SessionOptions};

struct Input(Arc<Mutex<Vec<u8>>>);
impl Write for Input {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl HostTransport for Input {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Title {
    title: String,
}

#[opcon::service(typescript = false)]
trait Application {
    fn read(request: Observe) -> Result<Snapshot, Failure>;
    fn title(request: Title) -> Result<String, Failure>;
}

struct App {
    scheduler: Scheduler,
    terminal: TerminalOperations,
    title: String,
}
impl ApplicationSync for App {
    fn read(&mut self, request: Observe) -> Result<Snapshot, Failure> {
        let Operation::Complete(value) = self
            .terminal
            .dispatch(&mut self.scheduler, TerminalRequest::Observe { request })?
        else {
            panic!("observation is immediate")
        };
        Ok(serde_json::from_value(value).unwrap())
    }
    fn title(&mut self, request: Title) -> Result<String, Failure> {
        self.title = request.title;
        Ok(self.title.clone())
    }
}

#[test]
fn document_grants_do_not_authorize_unknown_operations() {
    let permissions = Permissions::read_only().allow("document").unwrap();
    for operation in [
        "document_start",
        "document_stop",
        "document_clear",
        "document_history",
        "document_search",
        "document_page",
        "document_output",
        "document_export",
    ] {
        permissions.authorize(operation).unwrap();
    }
    for operation in ["document_execute", "document_", "send", "spawn"] {
        assert_eq!(
            permissions.authorize(operation).unwrap_err().code,
            "permission_denied"
        );
    }
    assert_eq!(
        Permissions::all()
            .authorize("document_execute")
            .unwrap_err()
            .code,
        "permission_denied"
    );
}

#[test]
fn composed_service_uses_existing_host_scheduler_and_structured_input() {
    let input = Arc::new(Mutex::new(Vec::new()));
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::attach(SessionOptions::default(), Input(input.clone())).unwrap())
        .unwrap();
    scheduler
        .with_session(id, |session| session.feed(b"host-owned terminal"))
        .unwrap()
        .1
        .unwrap();
    let mut terminal = TerminalOperations::new(Permissions::all());
    terminal.set_latest(&scheduler, id).unwrap();
    let mut app = App {
        scheduler,
        terminal,
        title: String::new(),
    };
    let request =
        ApplicationContract::prepare(Surface::Rust, "title", json!({"title":"host-owned app"}))
            .unwrap();
    let result =
        ApplicationContract::into_result(ApplicationContract::dispatch_sync(&mut app, request))
            .unwrap();
    let value: serde_json::Value = result.into();
    assert_eq!(value, "host-owned app");
    let request = ApplicationContract::prepare(Surface::Rust, "read", json!({})).unwrap();
    let result =
        ApplicationContract::into_result(ApplicationContract::dispatch_sync(&mut app, request))
            .unwrap();
    let value: serde_json::Value = result.into();
    assert_eq!(value["session"]["id"], id.to_string());
    assert!(
        value["visible_text"]
            .as_str()
            .unwrap()
            .contains("host-owned terminal")
    );

    let Operation::Pending(mut pending) = app.terminal.call(&mut app.scheduler, Surface::Rust, "interact", json!({
        "actions":[{"kind":"send","text":"literal input\n"},{"kind":"expect","condition":{"geometry":{"columns":80,"rows":24}}}],
        "timeout_ms":2000
    })).unwrap() else { panic!("interaction must yield to the host loop") };
    let updates = app.scheduler.service();
    let OperationPoll::Complete(result) =
        pending.poll_updates(&mut app.scheduler, &updates).unwrap()
    else {
        panic!("ready sequence must complete")
    };
    assert_eq!(&*input.lock().unwrap(), b"literal input\n");
    assert_eq!(result["snapshot"]["session"]["id"], id.to_string());
    assert_eq!(app.scheduler.len(), 1);
    assert_eq!(app.title, "host-owned app");
}

#[test]
fn host_authority_precedes_input_and_wait_cancel_does_not_remove_session() {
    let input = Arc::new(Mutex::new(Vec::new()));
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::attach(SessionOptions::default(), Input(input.clone())).unwrap())
        .unwrap();
    let mut terminal = TerminalOperations::with_pending_limit(
        Permissions::read_only(),
        std::num::NonZeroUsize::new(1).unwrap(),
    );
    terminal.set_latest(&scheduler, id).unwrap();
    let result = terminal.call(
        &mut scheduler,
        Surface::Rust,
        "interact",
        json!({"actions":[{"kind":"send","text":"forbidden"}]}),
    );
    let Err(error) = result else {
        panic!("control must be denied")
    };
    assert_eq!(error.code, "permission_denied");
    assert!(input.lock().unwrap().is_empty());
    let Operation::Pending(mut pending) = terminal
        .call(
            &mut scheduler,
            Surface::Rust,
            "wait",
            json!({"condition":{"visible_text":"absent"}}),
        )
        .unwrap()
    else {
        panic!("wait must remain pending")
    };
    let updates = scheduler.service();
    assert!(matches!(
        pending.poll_updates(&mut scheduler, &updates),
        Ok(OperationPoll::Pending { .. })
    ));
    let Err(error) = terminal.call(
        &mut scheduler,
        Surface::Rust,
        "capture",
        json!({"condition":"prompt"}),
    ) else {
        panic!("host wait admission must be bounded")
    };
    assert_eq!(error.code, "overloaded");
    pending.cancellation_handle().cancel();
    let Err(error) = pending.poll_updates(&mut scheduler, &[]) else {
        panic!("cancel must complete wait")
    };
    assert_eq!(error.code, "cancelled");
    assert!(scheduler.session(id).is_some());
    drop(pending);
    let Operation::Pending(mut next) = terminal
        .call(
            &mut scheduler,
            Surface::Rust,
            "wait",
            json!({"condition":{"geometry":{"columns":80,"rows":24}}}),
        )
        .unwrap()
    else {
        panic!("released slot must be reusable")
    };
    assert!(matches!(
        next.poll_updates(&mut scheduler, &[]),
        Ok(OperationPoll::Complete(_))
    ));
}

#[cfg(feature = "standalone")]
#[tokio::test]
async fn pending_limit_rejects_work_without_blocking_control_or_cancellation() {
    let client =
        Client::with_pending_limit(Permissions::all(), std::num::NonZeroUsize::new(1).unwrap())
            .unwrap();
    client
        .call(
            Surface::Rust,
            "spawn",
            json!({"program":"/bin/sh","args":["-c","read hold"]}),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let cancellation = CancellationToken::new();
    let wait = client.call(
        Surface::Rust,
        "wait",
        json!({"condition":{"visible_text":"absent"}}),
        cancellation.clone(),
    );
    let mut wait = std::pin::pin!(wait);
    std::future::poll_fn(|context| {
        assert!(Future::poll(wait.as_mut(), context).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    let error = client
        .call(
            Surface::Rust,
            "interact",
            json!({"actions":[{"kind":"send","text":"must-not-send\n"}]}),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "overloaded");
    let observed = client
        .call(
            Surface::Rust,
            "resize",
            json!({"columns":90,"rows":30}),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(observed["session"]["columns"], 90);
    cancellation.cancel();
    assert_eq!(wait.await.unwrap_err().code, "cancelled");
    let result = client
        .call(
            Surface::Rust,
            "wait",
            json!({"condition":{"geometry":{"columns":90,"rows":30}}}),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["session"]["rows"], 30);
}

#[test]
fn read_only_capture_preserves_native_hold_and_returns_timeout_and_cancel_evidence() {
    let input = Arc::new(Mutex::new(Vec::new()));
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::attach(SessionOptions::default(), Input(input.clone())).unwrap())
        .unwrap();
    scheduler
        .with_session(id, |session| session.feed(b"\x1b[?2026hheld frame"))
        .unwrap()
        .1
        .unwrap();
    let mut terminal = TerminalOperations::new(Permissions::read_only());
    terminal.set_latest(&scheduler, id).unwrap();
    for (surface, field) in [
        (Surface::Rust, "session_id"),
        (Surface::Cli, "session"),
        (Surface::Mcp, "id"),
    ] {
        let mut arguments = json!({
            "condition":{"geometry":{"columns":80,"rows":24}},
            "timeout_ms":2000,
            "synchronization_timeout_ms":0
        });
        arguments[field] = json!(id.to_string());
        let Operation::Pending(mut pending) = terminal
            .call(&mut scheduler, surface, "capture", arguments)
            .unwrap()
        else {
            panic!("capture must yield to the host")
        };
        let updates = scheduler.service();
        let OperationPoll::Complete(result) =
            pending.poll_updates(&mut scheduler, &updates).unwrap()
        else {
            panic!("release fail-safe must complete capture")
        };
        assert_eq!(result["status"], "matched");
        assert_eq!(result["snapshot"]["session"]["id"], id.to_string());
        assert_eq!(result["evidence"]["condition_matched"], true);
        assert_eq!(result["evidence"]["output_barrier_reached"], true);
        assert_eq!(
            result["evidence"]["input_delivery"],
            serde_json::Value::Null
        );
        assert_eq!(result["evidence"]["release"], "timed_out");
        assert_eq!(result["evidence"]["synchronization"]["active"], true);
        assert!(result["evidence"]["revisions"]["frame"].is_number());
        assert!(
            scheduler
                .session(id)
                .unwrap()
                .synchronized_output()
                .unwrap()
                .active
        );
    }
    let Operation::Pending(mut timeout) = terminal
        .call(
            &mut scheduler,
            Surface::Rust,
            "capture",
            json!({"condition":{"visible_text":"absent"},"timeout_ms":0}),
        )
        .unwrap()
    else {
        panic!("capture must yield")
    };
    let OperationPoll::Complete(result) = timeout.poll_updates(&mut scheduler, &[]).unwrap() else {
        panic!("total timeout must return diagnostic state")
    };
    assert_eq!(result["status"], "timed_out");
    assert_eq!(
        result["evidence"]["condition_matched"],
        serde_json::Value::Null
    );
    assert_eq!(result["evidence"]["synchronization"]["active"], true);
    let Operation::Pending(mut cancelled) = terminal
        .call(
            &mut scheduler,
            Surface::Rust,
            "capture",
            json!({"condition":{"visible_text":"absent"}}),
        )
        .unwrap()
    else {
        panic!("capture must yield")
    };
    cancelled.cancellation_handle().cancel();
    let OperationPoll::Complete(result) = cancelled.poll_updates(&mut scheduler, &[]).unwrap()
    else {
        panic!("cancel must return diagnostic state")
    };
    assert_eq!(result["status"], "cancelled");
    assert_eq!(result["evidence"]["synchronization"]["active"], true);
    assert!(
        scheduler
            .session(id)
            .unwrap()
            .synchronized_output()
            .unwrap()
            .active
    );
    assert!(input.lock().unwrap().is_empty());
}

#[test]
fn guarded_input_rejects_changed_host_state_before_any_write() {
    let input = Arc::new(Mutex::new(Vec::new()));
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::attach(SessionOptions::default(), Input(input.clone())).unwrap())
        .unwrap();
    let mut terminal = TerminalOperations::new(Permissions::all());
    terminal.set_latest(&scheduler, id).unwrap();
    let guard = terminal_engine::automation::RevisionGuard::capture(scheduler.session(id).unwrap());
    let Operation::Pending(mut pending) = terminal
        .call(
            &mut scheduler,
            Surface::Rust,
            "interact",
            json!({"actions":[{"kind":"send","text":"do-not-write"}],"guard":guard}),
        )
        .unwrap()
    else {
        panic!("interaction must yield before input")
    };
    scheduler
        .with_session(id, |session| session.feed(b"changed state"))
        .unwrap()
        .1
        .unwrap();
    let Err(error) = terminal.call(
        &mut scheduler,
        Surface::Rust,
        "send",
        json!({"text":"do-not-write","guard":guard}),
    ) else {
        panic!("send must reject the stale guard")
    };
    assert_eq!(error.code, "stale_revision");
    let OperationPoll::Complete(value) = pending.poll_updates(&mut scheduler, &[]).unwrap() else {
        panic!("stale interaction must stop")
    };
    let result: contract::Interaction = serde_json::from_value(value).unwrap();
    assert_eq!(result.failure.unwrap().code, "stale_revision");
    assert!(result.receipts.is_empty());
    assert!(input.lock().unwrap().is_empty());
}

#[test]
fn accepted_interaction_cancellation_preserves_receipts_and_delivery_lookup() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .spawn_command(SessionOptions::default(), {
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", "cat >/dev/null"]);
            command
        })
        .unwrap();
    let mut terminal = TerminalOperations::new(Permissions::all());
    terminal.set_latest(&scheduler, id).unwrap();
    let Operation::Pending(mut pending) = terminal
        .call(
            &mut scheduler,
            Surface::Rust,
            "interact",
            json!({"actions":[
                {"kind":"send","text":"second"},
                {"kind":"delay","milliseconds":60000},
                {"kind":"send","text":"must-not-write"}
            ]}),
        )
        .unwrap()
    else {
        panic!("interaction must yield")
    };
    assert!(matches!(
        pending.poll_updates(&mut scheduler, &[]).unwrap(),
        OperationPoll::Pending { .. }
    ));
    pending.cancellation_handle().cancel();
    let OperationPoll::Complete(value) = pending.poll_updates(&mut scheduler, &[]).unwrap() else {
        panic!("cancelled interaction must return its admission evidence")
    };
    let result: contract::Interaction = serde_json::from_value(value).unwrap();
    assert_eq!(result.failure.unwrap().code, "cancelled");
    let [receipt] = result.receipts.as_slice() else {
        panic!("the accepted chunk must retain exactly one receipt")
    };
    assert_eq!(receipt.end - receipt.start, 6);
    assert_eq!(receipt.start, 0);
    let Operation::Complete(value) = terminal
        .call(
            &mut scheduler,
            Surface::Rust,
            "delivery",
            json!({"receipt":receipt}),
        )
        .unwrap()
    else {
        panic!("delivery lookup must be immediate")
    };
    let delivery: terminal_engine::InputDelivery = serde_json::from_value(value).unwrap();
    assert_eq!(delivery.accepted_bytes, 6);
    let Operation::Complete(value) = terminal
        .call(
            &mut scheduler,
            Surface::Rust,
            "send",
            json!({"text":"first"}),
        )
        .unwrap()
    else {
        panic!("send must return its admission result")
    };
    let sent: contract::Sent = serde_json::from_value(value).unwrap();
    assert!(sent.failure.is_none());
    let first_receipt = sent.receipt.unwrap();
    assert_eq!(first_receipt.end - first_receipt.start, 5);
    let diagnostics = scheduler
        .session(id)
        .unwrap()
        .transport_diagnostics()
        .unwrap();
    assert_eq!(first_receipt.start, receipt.end);
    assert_eq!(diagnostics.accepted_input_bytes, first_receipt.end);
}

#[test]
fn projected_pin_mismatch_never_reaches_host_input() {
    let input = Arc::new(Mutex::new(Vec::new()));
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::attach(SessionOptions::default(), Input(input.clone())).unwrap())
        .unwrap();
    let mut operations = TerminalOperations::new(Permissions::all());
    operations.set_latest(&scheduler, id).unwrap();
    let pin = serde_json::to_value(contract::TerminalContract::registry().identity(Surface::Mcp))
        .unwrap();
    let error = match operations.call_pinned(
        &mut scheduler,
        Surface::Cli,
        "send",
        json!({"text":"must-not-arrive"}),
        Some(&pin),
    ) {
        Err(error) => error,
        Ok(_) => panic!("a wrong-surface pin must fail"),
    };
    assert_eq!(error.code, "contract_mismatch");
    assert!(input.lock().unwrap().is_empty());
    let pin = serde_json::to_value(contract::TerminalContract::registry().identity(Surface::Cli))
        .unwrap();
    operations
        .call_pinned(
            &mut scheduler,
            Surface::Cli,
            "send",
            json!({"text":"accepted"}),
            Some(&pin),
        )
        .unwrap();
    assert_eq!(&*input.lock().unwrap(), b"accepted");
}

#[test]
fn workflow_permissions_validation_and_cancel_preserve_input_evidence() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .spawn_command(SessionOptions::default(), {
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", "cat >/dev/null"]);
            command
        })
        .unwrap();
    let guard = contract::RevisionGuard::capture(scheduler.session(id).unwrap());
    let request = json!({"steps":[
        {"id":"input","session":id,"action":{"type":"input","bytes":[120],"guard":guard}},
        {"id":"wait","session":id,"dependencies":["input"],
         "action":{"type":"wait","condition":{"visible_text":"never-produced"}}},
        {"id":"later","session":id,"dependencies":["wait"],
         "action":{"type":"input","bytes":[121],"guard":guard}}
    ]});
    let mut triggered = request.clone();
    triggered["steps"][0]["action"] =
        json!({"type":"input_from","bytes":[120],"step":"observation"});
    triggered["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"observation","session":id,"action":{"type":"capture"}}));
    for arguments in [&request, &triggered] {
        for permissions in [
            Permissions::read_only().allow("send").unwrap(),
            Permissions::read_only().allow("workflow").unwrap(),
        ] {
            let mut terminal = TerminalOperations::new(permissions);
            let Err(error) =
                terminal.call(&mut scheduler, Surface::Rust, "workflow", arguments.clone())
            else {
                panic!("workflow and input permissions must both be required")
            };
            assert_eq!(error.code, "permission_denied");
        }
    }
    let mut terminal = TerminalOperations::with_pending_limit(
        Permissions::all(),
        std::num::NonZeroUsize::new(1).unwrap(),
    );
    let mut invalid = request.clone();
    invalid["steps"][1]["dependencies"] = json!(["later"]);
    let Err(error) = terminal.call(&mut scheduler, Surface::Rust, "workflow", invalid) else {
        panic!("a cycle must be rejected before input")
    };
    assert_eq!(error.code, "invalid_workflow");
    let Err(error) = terminal.dispatch(
        &mut scheduler,
        TerminalRequest::Workflow {
            request: serde_json::from_value(
                json!({"steps":request["steps"],"timeout_ms":86_400_001}),
            )
            .unwrap(),
        },
    ) else {
        panic!("workflow deadlines must be bounded")
    };
    assert_eq!(error.code, "invalid_workflow");
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        0
    );
    let Operation::Pending(mut pending) = terminal
        .call(&mut scheduler, Surface::Rust, "workflow", request)
        .unwrap()
    else {
        panic!("workflow must run as host-owned pending work")
    };
    assert!(matches!(
        pending.poll_updates(&mut scheduler, &[]).unwrap(),
        OperationPoll::Pending { .. }
    ));
    let Err(error) = terminal.call(
        &mut scheduler,
        Surface::Rust,
        "wait",
        json!({"session_id":id,"condition":"prompt"}),
    ) else {
        panic!("workflow must share pending admission with other operations")
    };
    assert_eq!(error.code, "overloaded");
    pending.cancellation_handle().cancel();
    let OperationPoll::Complete(result) = pending.poll_updates(&mut scheduler, &[]).unwrap() else {
        panic!("cancellation must return structured workflow evidence")
    };
    assert_eq!(result["status"], "cancelled");
    assert_eq!(result["steps"][0]["status"], "succeeded");
    let receipt: terminal_engine::InputReceipt =
        serde_json::from_value(result["steps"][0]["result"]["receipt"].clone()).unwrap();
    assert_eq!(receipt.end - receipt.start, 1);
    assert_eq!(result["steps"][1]["diagnostic"]["code"], "cancelled");
    assert_eq!(result["steps"][2]["status"], "cancelled");
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        1
    );
    assert!(scheduler.session(id).is_some());
}

#[test]
fn effective_configuration_reports_applied_session_policy_without_granting_input() {
    let input = Arc::new(Mutex::new(Vec::new()));
    let mut options = SessionOptions::default();
    options.reply_policy = terminal_engine::ReplyPolicy::HostManaged;
    options.title_report_enabled = false;
    options.intelligence_retention.command_capacity = 7;
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::attach(options, Input(input.clone())).unwrap())
        .unwrap();
    scheduler
        .with_session(id, |session| {
            let mut options = terminal_engine::document::Options::default();
            options.max_commands = 2;
            options.max_bytes = 128;
            options.max_output_bytes = 16;
            session.start_document(options)
        })
        .unwrap()
        .1
        .unwrap();
    let mut terminal = TerminalOperations::new(Permissions::read_only());
    terminal.set_latest(&scheduler, id).unwrap();
    let Operation::Complete(report) = terminal
        .call(
            &mut scheduler,
            Surface::Cli,
            "effective_config",
            json!({"session":"latest"}),
        )
        .unwrap()
    else {
        panic!("configuration is immediate")
    };
    assert!(report["owner"].is_null());
    assert_eq!(report["session"]["session_id"], id.to_string());
    assert_eq!(
        report["session"]["terminal"]["reply_policy"],
        "host_managed"
    );
    assert_eq!(report["session"]["terminal"]["title_report_enabled"], false);
    assert_eq!(
        report["session"]["intelligence_retention"]["command_capacity"],
        7
    );
    assert_eq!(report["session"]["document"]["capturing"], true);
    assert_eq!(report["session"]["document"]["max_commands"], 2);
    assert_eq!(report["session"]["document"]["max_bytes"], 128);
    assert_eq!(report["session"]["document"]["max_output_bytes"], 16);
    let Err(error) = terminal.call(
        &mut scheduler,
        Surface::Mcp,
        "submit_reply",
        json!({"bytes":[27,91,48,110]}),
    ) else {
        panic!("read-only must not submit replies")
    };
    assert_eq!(error.code, "permission_denied");
    assert!(input.lock().unwrap().is_empty());
}

#[test]
fn host_reply_submission_needs_send_grant_and_host_managed_policy() {
    for reply_policy in [
        terminal_engine::ReplyPolicy::Native,
        terminal_engine::ReplyPolicy::Disabled,
        terminal_engine::ReplyPolicy::HostManaged,
    ] {
        let input = Arc::new(Mutex::new(Vec::new()));
        let mut options = SessionOptions::default();
        options.reply_policy = reply_policy;
        let mut scheduler = Scheduler::default();
        let id = scheduler
            .insert(Session::attach(options, Input(input.clone())).unwrap())
            .unwrap();
        let mut terminal = TerminalOperations::new(Permissions::read_only().allow("send").unwrap());
        terminal.set_latest(&scheduler, id).unwrap();
        let result = terminal.call(
            &mut scheduler,
            Surface::Mcp,
            "submit_reply",
            json!({"id":id,"bytes":[27,91,48,110]}),
        );
        if reply_policy == terminal_engine::ReplyPolicy::HostManaged {
            let Operation::Complete(value) = result.unwrap() else {
                panic!("reply submission is immediate")
            };
            assert_eq!(value["submitted_bytes"], 4);
            assert_eq!(&*input.lock().unwrap(), b"\x1b[0n");
        } else {
            assert!(result.is_err());
            assert!(input.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn trusted_launch_policy_is_validated_before_any_spawn() {
    let mut policies = policy::OperationPolicies::default();
    policies.launch.terminal.semantic_capture = terminal_engine::SemanticCapture::Full;
    let Err(error) = TerminalOperations::with_policies(Permissions::all(), policies) else {
        panic!("full capture without consent must fail at host setup")
    };
    assert_eq!(error.code, "consent_required");
}
