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
