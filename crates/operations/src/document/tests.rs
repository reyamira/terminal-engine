use crate::{Operation, Permissions, TerminalOperations, contract::Failure};
use opcon::Surface;
use serde_json::{Value, json};
use terminal_engine::{Scheduler, Session, SessionOptions};

fn call(
    operations: &mut TerminalOperations,
    scheduler: &mut Scheduler,
    tool: &str,
    arguments: Value,
) -> Result<Value, Failure> {
    match operations.call(scheduler, Surface::Rust, tool, arguments)? {
        Operation::Complete(value) => Ok(value),
        Operation::Pending(_) => panic!("document operations are immediate"),
    }
}

#[test]
fn explicit_consent_bounded_history_search_and_stop_preserve_privacy() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let mut operations = TerminalOperations::new(Permissions::all());
    operations.set_latest(&scheduler, id).unwrap();
    assert_eq!(
        call(
            &mut operations,
            &mut scheduler,
            "document_history",
            json!({})
        )
        .unwrap_err()
        .code,
        "document_disabled"
    );
    let mut start =
        json!({"capture_consent":false,"max_commands":2,"max_bytes":4096,"max_output_bytes":1024});
    assert_eq!(
        call(
            &mut operations,
            &mut scheduler,
            "document_start",
            start.clone()
        )
        .unwrap_err()
        .code,
        "consent_required"
    );
    assert!(scheduler.session(id).unwrap().document().is_none());
    start["capture_consent"] = json!(true);
    call(&mut operations, &mut scheduler, "document_start", start).unwrap();
    scheduler
        .with_session(id, |session| {
            session.feed(
                "\x1b]133;C\x07héllo héllo\x1b]133;D;2\x07\r\n\x1b]133;C\x07second\x1b]133;D;0\x07"
                    .as_bytes(),
            )
        })
        .unwrap()
        .1
        .unwrap();
    let history = call(
        &mut operations,
        &mut scheduler,
        "document_history",
        json!({"limit":1}),
    )
    .unwrap();
    assert_eq!(history["commands"][0]["output"]["value"], "héllo héllo");
    assert_eq!(history["commands"][0]["exit_code"], 2);
    assert!(history["commands"][0].get("screen").is_none());
    assert_eq!(history["has_more"], true);
    let next = call(
        &mut operations,
        &mut scheduler,
        "document_history",
        json!({"after":history["next_after"]}),
    )
    .unwrap();
    assert_eq!(next["commands"][0]["output"]["value"], "second");
    let search = call(
        &mut operations,
        &mut scheduler,
        "document_search",
        json!({"literal":"héllo","offset":1,"limit":1}),
    )
    .unwrap();
    assert_eq!(search["matches"][0]["range"], json!({"start":7,"end":13}));
    call(&mut operations, &mut scheduler, "document_stop", json!({})).unwrap();
    scheduler
        .with_session(id, |session| {
            session.feed(b"\r\n\x1b]133;C\x07secret\x1b]133;D;0\x07")
        })
        .unwrap()
        .1
        .unwrap();
    let history = call(
        &mut operations,
        &mut scheduler,
        "document_history",
        json!({}),
    )
    .unwrap();
    assert_eq!(history["capturing"], false);
    assert_eq!(history["gaps"]["evicted_commands"], 1);
    assert!(!history.to_string().contains("secret"));
    assert!(
        call(
            &mut operations,
            &mut scheduler,
            "document_search",
            json!({"literal":"secret"})
        )
        .unwrap()["matches"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    call(&mut operations, &mut scheduler, "document_clear", json!({})).unwrap();
    assert!(scheduler.session(id).unwrap().document().is_none());
    assert_eq!(
        call(
            &mut operations,
            &mut scheduler,
            "document_history",
            json!({})
        )
        .unwrap_err()
        .code,
        "document_disabled"
    );
}

#[test]
fn document_access_requires_host_permission_and_limits_validate_before_capture() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let mut operations = TerminalOperations::new(Permissions::read_only());
    operations.set_latest(&scheduler, id).unwrap();
    for (tool, arguments) in [
        (
            "document_start",
            json!({"capture_consent":true,"max_commands":2,"max_bytes":1024,"max_output_bytes":1024}),
        ),
        ("document_history", json!({})),
        ("document_search", json!({"literal":"secret"})),
        ("document_stop", json!({})),
        ("document_clear", json!({})),
    ] {
        assert_eq!(
            call(&mut operations, &mut scheduler, tool, arguments)
                .unwrap_err()
                .code,
            "permission_denied"
        );
    }
    let mut operations = TerminalOperations::new(Permissions::all());
    operations.set_latest(&scheduler, id).unwrap();
    for invalid in [
        json!({"capture_consent":true,"max_commands":0,"max_bytes":1024,"max_output_bytes":1024}),
        json!({"capture_consent":true,"max_commands":1,"max_bytes":8388609,"max_output_bytes":1024}),
        json!({"capture_consent":true,"max_commands":1,"max_bytes":64,"max_output_bytes":65}),
        json!({"capture_consent":true,"max_commands":1,"max_bytes":100000,"max_output_bytes":65537}),
    ] {
        assert!(call(&mut operations, &mut scheduler, "document_start", invalid).is_err());
        assert!(scheduler.session(id).unwrap().document().is_none());
    }
}

#[test]
fn document_pages_bind_queries_and_exports_require_disclosure() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let mut operations = TerminalOperations::new(Permissions::all());
    operations.set_latest(&scheduler, id).unwrap();
    call(
        &mut operations,
        &mut scheduler,
        "document_start",
        json!({"capture_consent":true,"max_commands":8,"max_bytes":8192,"max_output_bytes":2048}),
    )
    .unwrap();
    scheduler
        .with_session(id, |session| {
            session.feed(
                b"\x1b]133;C\x07first\x1b]133;D;1\x07\r\n\x1b]133;C\x07second\x1b]133;D;0\x07",
            )
        })
        .unwrap()
        .1
        .unwrap();
    let first = call(
        &mut operations,
        &mut scheduler,
        "document_page",
        json!({"limit":1}),
    )
    .unwrap();
    let typed: super::PageResult = serde_json::from_value(first.clone()).unwrap();
    assert_eq!(typed.commands[0].exit_code, Some(1));
    let next = first["next_cursor"].clone();
    let second = call(
        &mut operations,
        &mut scheduler,
        "document_page",
        json!({"limit":1,"cursor":next}),
    )
    .unwrap();
    assert_eq!(second["commands"][0]["output"]["value"], "second");
    assert!(
        call(
            &mut operations,
            &mut scheduler,
            "document_page",
            json!({"limit":1,"cursor":next,"query":{"exit":"success"}})
        )
        .is_err()
    );
    let export = call(
        &mut operations,
        &mut scheduler,
        "document_export",
        json!({"max_bytes":8192}),
    )
    .unwrap();
    let safe: Value = serde_json::from_str(export["document_json"].as_str().unwrap()).unwrap();
    assert_eq!(safe["commands"][0]["output"]["value"], "privacy");
    assert!(!safe.to_string().contains("first"));
    let export = call(
        &mut operations,
        &mut scheduler,
        "document_export",
        json!({"max_bytes":8192,"output":true,"query":{"exit":"success"}}),
    )
    .unwrap();
    let disclosed: Value = serde_json::from_str(export["document_json"].as_str().unwrap()).unwrap();
    assert_eq!(disclosed["commands"].as_array().unwrap().len(), 1);
    assert_eq!(disclosed["commands"][0]["output"]["value"], "second");
    assert!(
        call(
            &mut operations,
            &mut scheduler,
            "document_export",
            json!({"max_bytes":1})
        )
        .is_err()
    );
    let mut observer = TerminalOperations::new(Permissions::read_only());
    observer.set_latest(&scheduler, id).unwrap();
    assert_eq!(
        call(&mut observer, &mut scheduler, "document_page", json!({}))
            .unwrap_err()
            .code,
        "permission_denied"
    );
    assert_eq!(
        call(
            &mut observer,
            &mut scheduler,
            "document_export",
            json!({"max_bytes":8192})
        )
        .unwrap_err()
        .code,
        "permission_denied"
    );
}
