use super::*;

fn update(
    contexts: &mut Vec<ExecutionContext>,
    payload: &[u8],
    exit: &mut Option<ContextExit>,
) -> bool {
    super::update(contexts, payload, exit).changed
}

#[test]
fn returns_replace_metadata_and_close_descendants() {
    let mut contexts = Vec::new();
    let mut exit = None;
    assert!(update(
        &mut contexts,
        b"start=shell;type=shell;user=alice;cwd=/old",
        &mut exit
    ));
    assert!(update(
        &mut contexts,
        b"start=command;type=command;comm=tool",
        &mut exit
    ));
    assert!(update(
        &mut contexts,
        b"start=shell;hostname=local",
        &mut exit
    ));
    assert_eq!(contexts.len(), 1);
    assert_eq!(contexts[0].kind, None);
    assert_eq!(contexts[0].user, None);
    assert_eq!(contexts[0].cwd, None);
    assert_eq!(contexts[0].hostname.as_deref(), Some("local"));
    assert_eq!(exit, None);
    assert!(!update(
        &mut contexts,
        b"start=shell;hostname=local",
        &mut exit
    ));
    assert!(!update(&mut contexts, b"end=command", &mut exit));
    assert!(update(&mut contexts, b"start=child", &mut exit));
    assert!(update(&mut contexts, b"end=shell", &mut exit));
    assert!(contexts.is_empty());
}

#[test]
fn identities_and_values_decode_escapes_without_lossy_identity_changes() {
    let mut contexts = Vec::new();
    let mut exit = None;
    assert!(update(
        &mut contexts,
        b"start=a\\x3bb\\x5cc;cwd=/a\\x3bb\\x5cc;user=alice;type=future-kind",
        &mut exit,
    ));
    assert_eq!(contexts[0].id, "a;b\\c");
    assert_eq!(contexts[0].cwd.as_deref(), Some("/a;b\\c"));
    assert_eq!(
        contexts[0].kind,
        Some(ExecutionContextKind::Unknown("future-kind".into()))
    );
    assert!(!update(&mut contexts, b"end=a\\x3bb\\c", &mut exit));
    assert!(update(&mut contexts, b"end=a\\x3Bb\\x5Cc", &mut exit));
    assert!(contexts.is_empty());
}

#[test]
fn invalid_fields_do_not_hide_valid_metadata_and_duplicates_are_first_valid() {
    let mut contexts = Vec::new();
    let mut exit = None;
    assert!(update(
        &mut contexts,
        b"start=id;user=bad\\escape;user=alice;user=mallory;pid=-1;pid=42;pid=43;type=command;type=shell;cwd=bad\x7f;hostname=host;comm=\xff;future=ignored;broken",
        &mut exit,
    ));
    let context = &contexts[0];
    assert_eq!(context.user.as_deref(), Some("alice"));
    assert_eq!(context.pid, Some(42));
    assert_eq!(context.kind, Some(ExecutionContextKind::Command));
    assert_eq!(context.cwd, None);
    assert_eq!(context.comm, None);
    assert_eq!(context.hostname.as_deref(), Some("host"));
    let original = contexts.clone();
    for invalid in [
        b"start=".as_slice(),
        b"start=non\xffascii",
        b"start=bad\x7fid",
        b"start=bad\\",
        b"unknown=id",
    ] {
        assert!(!update(&mut contexts, invalid, &mut exit));
        assert_eq!(contexts, original);
    }
    assert!(!update(
        &mut contexts,
        format!("start={}", "a".repeat(65)).as_bytes(),
        &mut exit
    ));
    assert!(update(
        &mut contexts,
        format!("start={}", "a".repeat(64)).as_bytes(),
        &mut exit
    ));
}

#[test]
fn limits_preserve_ancestors_but_allow_updates_and_matching_ends() {
    let mut contexts = Vec::new();
    let mut exit = None;
    for index in 0..MAX_DEPTH {
        assert!(update(
            &mut contexts,
            format!("start={index}").as_bytes(),
            &mut exit
        ));
    }
    assert!(!update(&mut contexts, b"start=overflow", &mut exit));
    assert_eq!(contexts[0].id, "0");
    assert!(!update(&mut contexts, b"end=overflow", &mut exit));
    assert!(update(&mut contexts, b"start=0;comm=parent", &mut exit));
    assert_eq!(contexts.len(), 1);
    assert_eq!(contexts[0].comm.as_deref(), Some("parent"));
    assert!(update(&mut contexts, b"end=0", &mut exit));
    assert!(contexts.is_empty());
}

#[test]
fn command_end_records_only_safe_metadata_and_new_start_clears_it() {
    let mut contexts = Vec::new();
    let mut exit = None;
    assert!(update(
        &mut contexts,
        b"start=cmd;type=command;cmdline=secret;machineid=private;bootid=private;pidfdid=123",
        &mut exit
    ));
    let serialized = serde_json::to_string(&contexts).unwrap();
    assert!(!serialized.contains("secret"));
    assert!(!serialized.contains("private"));
    assert!(!serialized.contains("pidfd"));
    assert!(update(&mut contexts, b"start=child;type=app", &mut exit));
    assert!(update(&mut contexts, b"end=cmd;exit=unknown;exit=crash;exit=success;status=256;status=139;status=0;signal=secret text;signal=SIGSEGV;signal=SIGKILL;cmdline=secret", &mut exit));
    assert!(contexts.is_empty());
    assert_eq!(
        exit,
        Some(ContextExit {
            source: IntelligenceSource::ExecutionContext,
            context_id: "cmd".into(),
            reason: Some(ContextExitReason::Crash),
            status: Some(139),
            signal: Some("SIGSEGV".into()),
        })
    );
    let retained = exit.clone();
    assert!(!update(&mut contexts, b"start=", &mut exit));
    assert!(!update(
        &mut contexts,
        b"end=missing;exit=success",
        &mut exit
    ));
    assert_eq!(exit, retained);
    assert!(update(&mut contexts, b"start=next", &mut exit));
    assert_eq!(exit, None);
    assert!(update(
        &mut contexts,
        b"end=next;exit=failure;status=1",
        &mut exit
    ));
    assert_eq!(exit, None);
}

#[test]
fn display_fields_remove_invisible_formats_and_bound_multibyte_text() {
    let mut contexts = Vec::new();
    let mut exit = None;
    let payload = format!(
        "start=id;user=al\u{202e}ice;cwd={};pid=18446744073709551616;comm=tool",
        "é".repeat(3000)
    );
    assert!(update(&mut contexts, payload.as_bytes(), &mut exit));
    assert_eq!(contexts[0].user.as_deref(), Some("alice"));
    assert_eq!(contexts[0].cwd.as_ref().unwrap().len(), 4096);
    assert_eq!(contexts[0].pid, None);
    assert_eq!(contexts[0].comm.as_deref(), Some("tool"));
}

#[test]
fn end_without_metadata_and_start_update_clear_previous_exit() {
    let mut contexts = Vec::new();
    let mut exit = None;
    assert!(update(&mut contexts, b"start=shell;type=shell", &mut exit));
    assert!(update(&mut contexts, b"start=cmd;type=command", &mut exit));
    assert!(update(&mut contexts, b"end=cmd", &mut exit));
    assert_eq!(exit.as_ref().unwrap().context_id, "cmd");
    assert_eq!(exit.as_ref().unwrap().reason, None);
    assert_eq!(exit.as_ref().unwrap().status, None);
    assert_eq!(exit.as_ref().unwrap().signal, None);
    assert!(update(&mut contexts, b"start=shell;type=shell", &mut exit));
    assert_eq!(exit, None);
    assert!(!update(&mut contexts, b"start=shell;type=shell", &mut exit));
}

#[test]
fn unknown_type_does_not_become_known_through_display_sanitization() {
    let mut contexts = Vec::new();
    let mut exit = None;
    let payload = "start=id;type=com\u{202e}mand";
    assert!(update(&mut contexts, payload.as_bytes(), &mut exit));
    assert_eq!(
        contexts[0].kind,
        Some(ExecutionContextKind::Unknown("command".into())),
    );
    assert!(update(
        &mut contexts,
        b"end=id;exit=success;status=0",
        &mut exit
    ));
    assert_eq!(exit, None);
    assert!(update(
        &mut contexts,
        b"start=escaped;type=future\\x5ckind\\x3bname",
        &mut exit
    ));
    assert_eq!(
        contexts[0].kind,
        Some(ExecutionContextKind::Unknown("future\\kind;name".into())),
    );
}
