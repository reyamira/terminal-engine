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

#[test]
fn host_capture_ceilings_validate_and_allow_larger_explicit_requests() {
    let defaults = super::Policy::default();
    let partial: super::Policy = serde_json::from_value(json!({"allow_screens":true})).unwrap();
    assert_eq!(
        partial,
        super::Policy {
            allow_screens: true,
            ..defaults
        }
    );
    for policy in [
        super::Policy {
            max_commands: 0,
            ..defaults
        },
        super::Policy {
            max_bytes: 0,
            ..defaults
        },
        super::Policy {
            max_output_bytes: 0,
            ..defaults
        },
        super::Policy {
            max_output_bytes: defaults.max_bytes + 1,
            ..defaults
        },
    ] {
        assert_eq!(policy.validate().unwrap_err().code, "invalid_policy");
    }
    let policy = super::Policy {
        max_commands: defaults.max_commands + 1,
        max_bytes: defaults.max_bytes + 1,
        max_output_bytes: defaults.max_output_bytes + 1,
        ..defaults
    };
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    for request in [
        json!({"capture_consent":true,"max_commands":policy.max_commands + 1,
            "max_bytes":policy.max_bytes,"max_output_bytes":policy.max_output_bytes}),
        json!({"capture_consent":true,"max_commands":policy.max_commands,
            "max_bytes":policy.max_bytes + 1,"max_output_bytes":policy.max_output_bytes}),
        json!({"capture_consent":true,"max_commands":policy.max_commands,
            "max_bytes":policy.max_bytes,"max_output_bytes":policy.max_output_bytes + 1}),
    ] {
        assert_eq!(
            super::start(
                &mut scheduler,
                id,
                serde_json::from_value(request).unwrap(),
                &policy
            )
            .unwrap_err()
            .code,
            "invalid_input"
        );
        assert!(scheduler.session(id).unwrap().document().is_none());
    }
    let request = serde_json::from_value(json!({
        "capture_consent":true,"max_commands":policy.max_commands,
        "max_bytes":policy.max_bytes,"max_output_bytes":policy.max_output_bytes
    }))
    .unwrap();
    super::start(&mut scheduler, id, request, &policy).unwrap();
    assert!(
        scheduler
            .session(id)
            .unwrap()
            .document()
            .unwrap()
            .is_capturing()
    );
}

#[test]
fn screen_capture_needs_host_permission_and_separate_consent_without_disclosure() {
    for (allow_screens, capture_screens, screen_capture_consent, error) in [
        (false, true, false, Some("permission_denied")),
        (false, true, true, Some("permission_denied")),
        (true, true, false, Some("consent_required")),
        (true, true, true, None),
        (false, false, true, None),
        (true, false, true, None),
    ] {
        let mut scheduler = Scheduler::default();
        let id = scheduler
            .insert(Session::replay(SessionOptions::default()).unwrap())
            .unwrap();
        let policy = super::Policy {
            allow_screens,
            ..super::Policy::default()
        };
        let request: super::Start = serde_json::from_value(json!({
            "capture_consent":true,"capture_screens":capture_screens,
            "screen_capture_consent":screen_capture_consent,
            "max_commands":2,"max_bytes":policy.max_bytes,"max_output_bytes":1024
        }))
        .unwrap();
        let result = super::start(&mut scheduler, id, request, &policy);
        if let Some(error) = error {
            assert_eq!(result.unwrap_err().code, error);
            assert!(scheduler.session(id).unwrap().document().is_none());
            continue;
        }
        result.unwrap();
        scheduler
            .with_session(id, |session| {
                session.feed(b"\x1b]133;C\x07visible\x1b]133;D;0\x07")
            })
            .unwrap()
            .1
            .unwrap();
        let document = scheduler.session(id).unwrap().document().unwrap();
        let command = document.commands().next().unwrap();
        assert_eq!(
            matches!(
                command.screen,
                terminal_engine::document::Screen::Snapshot(_)
            ),
            capture_screens
        );
        let history =
            super::history(&scheduler, id, serde_json::from_value(json!({})).unwrap()).unwrap();
        assert!(history["commands"][0].get("screen").is_none());
        let page = super::page(&scheduler, id, serde_json::from_value(json!({})).unwrap()).unwrap();
        assert!(page["commands"][0].get("screen").is_none());
        let export = super::export(
            &scheduler,
            id,
            serde_json::from_value(json!({"output":true,"max_bytes":8192})).unwrap(),
        )
        .unwrap();
        let exported: Value =
            serde_json::from_str(export["document_json"].as_str().unwrap()).unwrap();
        assert_eq!(exported["commands"][0]["output"]["value"], "visible");
        assert_eq!(exported["commands"][0]["screen"]["status"], "unavailable");
        assert_eq!(
            exported["commands"][0]["screen"]["value"],
            if capture_screens {
                "privacy"
            } else {
                "disabled"
            }
        );
    }
}

#[test]
fn oversized_output_is_unavailable_and_wire_limits_do_not_follow_host_ceilings() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let policy = super::Policy {
        max_commands: 2048,
        max_bytes: 16 * 1024 * 1024,
        max_output_bytes: 1024 * 1024,
        ..super::Policy::default()
    };
    let request: super::Start = serde_json::from_value(json!({
        "capture_consent":true,"max_commands":2048,
        "max_bytes":policy.max_bytes,"max_output_bytes":4
    }))
    .unwrap();
    assert!(!request.capture_screens);
    assert!(!request.screen_capture_consent);
    super::start(&mut scheduler, id, request, &policy).unwrap();
    scheduler
        .with_session(id, |session| {
            session.feed(b"\x1b]133;C\x07too long\x1b]133;D;0\x07")
        })
        .unwrap()
        .1
        .unwrap();
    let history =
        super::history(&scheduler, id, serde_json::from_value(json!({})).unwrap()).unwrap();
    assert_eq!(
        history["commands"][0]["output"],
        json!({"status":"unavailable","value":"capacity"})
    );
    assert_eq!(
        super::page(
            &scheduler,
            id,
            serde_json::from_value(json!({"limit":129})).unwrap()
        )
        .unwrap_err()
        .code,
        "invalid_input"
    );
    assert_eq!(
        super::history(
            &scheduler,
            id,
            serde_json::from_value(json!({"limit":129})).unwrap()
        )
        .unwrap_err()
        .code,
        "invalid_input"
    );
    assert_eq!(
        super::export(
            &scheduler,
            id,
            serde_json::from_value(json!({"max_bytes":524289,"output":true})).unwrap()
        )
        .unwrap_err()
        .code,
        "invalid_input"
    );
}

#[test]
fn output_chunks_preserve_utf8_and_report_exact_continuation() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let request = serde_json::from_value(json!({
        "capture_consent":true,"max_commands":2,"max_bytes":4096,"max_output_bytes":1024
    }))
    .unwrap();
    super::start(&mut scheduler, id, request, &super::Policy::default()).unwrap();
    scheduler
        .with_session(id, |session| {
            session.feed("\x1b]133;C\x07aé🦀z\x1b]133;D;0\x07".as_bytes())
        })
        .unwrap()
        .1
        .unwrap();
    let reference = scheduler
        .session(id)
        .unwrap()
        .document()
        .unwrap()
        .commands()
        .next()
        .unwrap()
        .reference;
    let defaults: super::OutputRequest = serde_json::from_value(json!({
        "reference":reference
    }))
    .unwrap();
    assert_eq!(defaults.offset, 0);
    assert_eq!(defaults.max_bytes, 65536);
    let mut combined = String::new();
    for (offset, max_bytes, text, next_offset) in [
        (0, 4, "aé", Some(3)),
        (3, 4, "🦀", Some(7)),
        (7, 4, "z", None),
        (8, 4, "", None),
    ] {
        let result = super::output(
            &scheduler,
            id,
            serde_json::from_value(json!({
                "reference":reference,"offset":offset,"max_bytes":max_bytes
            }))
            .unwrap(),
        )
        .unwrap();
        let typed: super::OutputResult = serde_json::from_value(result.clone()).unwrap();
        assert_eq!(typed.reference, reference);
        assert_eq!(typed.total_bytes, Some(8));
        assert_eq!(typed.next_offset, next_offset);
        assert_eq!(result["output"], json!({"status":"available","value":text}));
        assert!(result.get("screen").is_none());
        combined.push_str(text);
    }
    assert_eq!(combined, "aé🦀z");
    for (offset, max_bytes) in [(2, 4), (4, 4), (9, 4), (1, 1), (0, 0), (0, 65537)] {
        assert_eq!(
            super::output(
                &scheduler,
                id,
                serde_json::from_value(json!({
                    "reference":reference,"offset":offset,"max_bytes":max_bytes
                }))
                .unwrap()
            )
            .unwrap_err()
            .code,
            "invalid_input"
        );
    }
}

#[test]
fn output_chunks_reject_evicted_or_foreign_references() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let request = serde_json::from_value(json!({
        "capture_consent":true,"max_commands":1,"max_bytes":4096,"max_output_bytes":1024
    }))
    .unwrap();
    super::start(&mut scheduler, id, request, &super::Policy::default()).unwrap();
    scheduler
        .with_session(id, |session| {
            session.feed(b"\x1b]133;C\x07first\x1b]133;D;0\x07")
        })
        .unwrap()
        .1
        .unwrap();
    let reference = scheduler
        .session(id)
        .unwrap()
        .document()
        .unwrap()
        .commands()
        .next()
        .unwrap()
        .reference;
    scheduler
        .with_session(id, |session| {
            session.feed(b"\r\n\x1b]133;C\x07second\x1b]133;D;0\x07")
        })
        .unwrap()
        .1
        .unwrap();
    for reference in [
        serde_json::to_value(reference).unwrap(),
        json!({"document":"00000000-0000-0000-0000-000000000000","sequence":1}),
    ] {
        assert_eq!(
            super::output(
                &scheduler,
                id,
                serde_json::from_value(json!({
                    "reference":reference
                }))
                .unwrap()
            )
            .unwrap_err()
            .code,
            "missing_command"
        );
    }
}

#[test]
fn output_chunks_keep_unavailable_output_explicit() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let request = serde_json::from_value(json!({
        "capture_consent":true,"max_commands":1,"max_bytes":4096,"max_output_bytes":1
    }))
    .unwrap();
    super::start(&mut scheduler, id, request, &super::Policy::default()).unwrap();
    scheduler
        .with_session(id, |session| {
            session.feed(b"\x1b]133;C\x07oversized\x1b]133;D;0\x07")
        })
        .unwrap()
        .1
        .unwrap();
    let reference = scheduler
        .session(id)
        .unwrap()
        .document()
        .unwrap()
        .commands()
        .next()
        .unwrap()
        .reference;
    let result = super::output(
        &scheduler,
        id,
        serde_json::from_value(json!({
            "reference":reference
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        result["output"],
        json!({"status":"unavailable","value":"capacity"})
    );
    assert!(result["total_bytes"].is_null());
    assert!(result["next_offset"].is_null());
    assert_eq!(
        super::output(
            &scheduler,
            id,
            serde_json::from_value(json!({
                "reference":reference,"offset":1
            }))
            .unwrap()
        )
        .unwrap_err()
        .code,
        "invalid_input"
    );
}

#[test]
fn metadata_pages_expose_references_without_disclosing_oversized_output() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(
            Session::replay(
                SessionOptions::default()
                    .with_size(8192, 65)
                    .with_cell_size(1, 1),
            )
            .unwrap(),
        )
        .unwrap();
    let policy = super::Policy {
        max_output_bytes: 1024 * 1024,
        ..super::Policy::default()
    };
    let request = serde_json::from_value(json!({
        "capture_consent":true,"max_commands":2,
        "max_bytes":policy.max_bytes,"max_output_bytes":policy.max_output_bytes
    }))
    .unwrap();
    super::start(&mut scheduler, id, request, &policy).unwrap();
    let text = "x".repeat(512 * 1024 + 1);
    scheduler
        .with_session(id, |session| {
            session.feed(b"\x1b]133;C\x07").unwrap();
            session.feed(text.as_bytes()).unwrap();
            session.feed(b"\x1b]133;D;0\x07")
        })
        .unwrap()
        .1
        .unwrap();
    assert_eq!(
        super::page(&scheduler, id, serde_json::from_value(json!({})).unwrap())
            .unwrap_err()
            .code,
        "response_too_large"
    );
    let metadata = super::page(
        &scheduler,
        id,
        serde_json::from_value(json!({
            "output":false
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        metadata["commands"][0]["output"],
        json!({"status":"unavailable","value":"privacy"})
    );
    let reference = metadata["commands"][0]["reference"].clone();
    let mut actual = String::new();
    let mut offset = 0;
    loop {
        let result = super::output(
            &scheduler,
            id,
            serde_json::from_value(json!({
                "reference":reference,"offset":offset
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(result["total_bytes"], text.len());
        actual.push_str(result["output"]["value"].as_str().unwrap());
        let Some(next) = result["next_offset"].as_u64() else {
            break;
        };
        assert!(next > offset);
        offset = next;
    }
    assert_eq!(actual, text);
}
