use super::*;

fn b64(value: &str) -> String {
    STANDARD.encode(value)
}

#[test]
fn atomic_patches_require_an_agent_and_report_effective_changes() {
    let mut agent = None;
    assert!(!update(
        &mut agent,
        b"Status=running;SessionTitle=aGVsbG8=",
        1
    ));
    assert!(update(
        &mut agent,
        b"Status=running;CodeAgent=codex;Version=1",
        1
    ));
    assert!(update(
        &mut agent,
        b"Detail=before-tool-call;Status=awaiting-approval",
        1
    ));
    let current = agent.as_ref().unwrap();
    assert_eq!(current.source, IntelligenceSource::AgentMetadata);
    assert_eq!(current.status, Some(AgentStatus::AwaitingApproval));
    assert_eq!(current.detail.as_deref(), Some("before-tool-call"));
    assert!(update(&mut agent, b"Status=;Detail=", 1));
    assert_eq!(agent.as_ref().unwrap().status, None);
    assert!(update(&mut agent, b"CodeAgent=;Status=running", 1));
    assert_eq!(agent, None);
    assert!(!update(&mut agent, b"CodeAgent=", 1));
}

#[test]
fn identity_changes_do_not_inherit_previous_session_fields() {
    let mut agent = None;
    assert!(update(
        &mut agent,
        b"CodeAgent=codex;SessionId=YQ==;Status=running;TaskProgress=1/2;Mode=cGxhbg==",
        1
    ));
    assert!(update(&mut agent, b"SessionId=Yg==;Detail=thinking", 1));
    let current = agent.as_ref().unwrap();
    assert_eq!(current.code_agent, "codex");
    assert_eq!(current.session_id.as_deref(), Some("b"));
    assert_eq!(current.status, None);
    assert_eq!(current.mode, None);
    assert_eq!(current.task_progress, None);
    assert_eq!(current.detail.as_deref(), Some("thinking"));
    assert!(update(&mut agent, b"CodeAgent=claude;Status=idle", 1));
    assert_eq!(agent.as_ref().unwrap().session_id, None);
    assert_eq!(agent.as_ref().unwrap().detail, None);
    assert!(update(
        &mut agent,
        b"SessionId=Yw==;SessionTitle=dGl0bGU=",
        1
    ));
    assert!(update(&mut agent, b"SessionId=", 1));
    assert_eq!(agent.as_ref().unwrap().session_title, None);
}

#[test]
fn opaque_ids_remain_exact_while_display_fields_are_sanitized() {
    let mut agent = None;
    let identity = "session:α;id=1";
    let display = "hello\u{202e}\0world";
    let payload = format!(
        "CodeAgent=codex;SessionId={};SessionTitle={};ProjectFolder={};WorkTree={};Mode={};Detail={};TaskList={}",
        b64(identity),
        b64(display),
        b64("/project"),
        b64("/worktree"),
        b64("plan"),
        b64("tool;name=value"),
        b64("first\nsecond\0\u{202e}")
    );
    assert!(update(&mut agent, payload.as_bytes(), 1));
    let current = agent.as_ref().unwrap();
    assert_eq!(current.session_id.as_deref(), Some(identity));
    assert_eq!(current.session_title.as_deref(), Some("helloworld"));
    assert_eq!(current.project_folder.as_deref(), Some("/project"));
    assert_eq!(current.work_tree.as_deref(), Some("/worktree"));
    assert_eq!(current.mode.as_deref(), Some("plan"));
    assert_eq!(current.detail.as_deref(), Some("tool;name=value"));
    assert_eq!(current.task_list.as_ref().unwrap(), &["first", "second"]);
    let invalid = format!(
        "SessionId={};Status=finished",
        b64("session:\u{202e}α;id=1")
    );
    assert!(!update(&mut agent, invalid.as_bytes(), 1));
    assert_eq!(
        agent.as_ref().unwrap().session_title.as_deref(),
        Some("helloworld")
    );
}

#[test]
fn invalid_fields_and_executable_extensions_cannot_change_metadata() {
    let mut agent = None;
    assert!(update(
        &mut agent,
        b"CodeAgent=codex;SessionId=YQ==;Status=idle;Detail=thinking;TaskProgress=1/2",
        1
    ));
    let original = agent.clone();
    for payload in [
        "CodeAgent=other;Version=2;Status=running",
        "Version=garbage;CodeAgent=",
        "Status=down;SessionId=/w==;SessionTitle=%%%",
        "TaskProgress=3/2;Detail=/w==",
        "TaskProgress=0/0",
        "TaskProgress=+1/2",
        "TaskProgress=1/4294967296",
        "TaskProgress=1/2/3",
        "MethodResume=cm0gLXJmIC8=;MethodFork=ZXhlYw==;UserVar:token=c2VjcmV0;Unknown=anything",
    ] {
        assert!(!update(&mut agent, payload.as_bytes(), 1), "{payload}");
        assert_eq!(agent, original, "{payload}");
    }
    assert!(update(&mut agent, b"Version=;Status=finished", 1));
    assert_eq!(agent.as_ref().unwrap().status, Some(AgentStatus::Finished));
}

#[test]
fn duplicate_keys_are_last_valid_write_wins() {
    let mut agent = None;
    assert!(update(&mut agent, b"CodeAgent=claude;CodeAgent=codex;Status=idle;Status=running;Status=invalid;Version=2;Version=1", 1));
    assert_eq!(agent.as_ref().unwrap().code_agent, "codex");
    assert_eq!(agent.as_ref().unwrap().status, Some(AgentStatus::Running));
    assert!(update(&mut agent, b"Status=error;Status=", 1));
    assert_eq!(agent.as_ref().unwrap().status, None);
    assert!(update(
        &mut agent,
        b"CodeAgent=;CodeAgent=claude;Status=idle",
        1
    ));
    assert_eq!(agent.as_ref().unwrap().code_agent, "claude");
}

#[test]
fn task_lists_and_fractions_have_explicit_bounds() {
    let mut agent = None;
    assert!(update(
        &mut agent,
        b"CodeAgent=codex;TaskProgress=4294967295/4294967295",
        1
    ));
    assert_eq!(
        agent.as_ref().unwrap().task_progress,
        Some(AgentTaskProgress {
            done: u32::MAX,
            total: u32::MAX
        })
    );
    let tasks = vec!["task"; TASK_LIMIT].join("\n");
    assert!(update(
        &mut agent,
        format!("TaskList={}", b64(&tasks)).as_bytes(),
        1
    ));
    assert!(!update(
        &mut agent,
        format!("TaskList={}", b64(&format!("{tasks}\nextra"))).as_bytes(),
        1
    ));
    assert!(!update(
        &mut agent,
        format!("TaskList={}", b64(&"x".repeat(TASK_BYTES + 1))).as_bytes(),
        1
    ));
    assert!(update(&mut agent, b"TaskList=;TaskProgress=", 1));
    assert_eq!(agent.as_ref().unwrap().task_list, None);
    assert_eq!(agent.as_ref().unwrap().task_progress, None);
}

#[test]
fn context_binding_survives_patches_but_not_identity_changes() {
    let mut agent = None;
    assert!(update(&mut agent, b"CodeAgent=codex;SessionId=YQ==", 1));
    assert_eq!(agent.as_ref().unwrap().context_id, None);
    agent.as_mut().unwrap().context_id = Some("terminal-context".to_owned());
    assert!(update(&mut agent, b"Status=running", 1));
    assert_eq!(
        agent.as_ref().unwrap().context_id.as_deref(),
        Some("terminal-context")
    );
    assert!(!update(
        &mut agent,
        b"ContextId=untrusted;UserVar:context_id=dW50cnVzdGVk",
        1
    ));
    assert_eq!(
        agent.as_ref().unwrap().context_id.as_deref(),
        Some("terminal-context")
    );
    assert!(update(&mut agent, b"SessionId=Yg==", 1));
    assert_eq!(agent.as_ref().unwrap().context_id, None);
    agent.as_mut().unwrap().context_id = Some("new-context".to_owned());
    assert!(update(&mut agent, b"CodeAgent=claude", 1));
    assert_eq!(agent.as_ref().unwrap().context_id, None);
}

#[test]
fn malformed_identity_cannot_patch_another_agent() {
    let mut agent = None;
    assert!(update(
        &mut agent,
        b"CodeAgent=custom-agent;Status=running",
        1
    ));
    assert!(!update(
        &mut agent,
        "CodeAgent=custom-agent\u{202e};Status=finished".as_bytes(),
        1
    ));
    assert!(!update(&mut agent, b"SessionId=bad!;Status=finished", 1));
    assert!(!update(&mut agent, b"CodeAgent=\xff;Status=finished", 1));
    assert_eq!(agent.as_ref().unwrap().status, Some(AgentStatus::Running));
}
