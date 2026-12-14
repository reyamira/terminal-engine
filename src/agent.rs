//! TAP OSC 26 reports are untrusted display metadata, not agent authority.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

use super::{IntelligenceSource, display_text};

const TASK_LIMIT: usize = 256;
const TASK_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentMetadata {
    pub source: IntelligenceSource,
    /// Terminal-bound context, never supplied by TAP.
    pub context_id: Option<String>,
    /// Opaque literal agent kind, not a verified executable or display-safe label.
    pub code_agent: String,
    /// Opaque identity, preserved exactly rather than display-sanitized.
    pub session_id: Option<String>,
    pub session_title: Option<String>,
    pub project_folder: Option<String>,
    pub work_tree: Option<String>,
    pub mode: Option<String>,
    pub status: Option<AgentStatus>,
    pub detail: Option<String>,
    pub task_list: Option<Vec<String>>,
    pub task_progress: Option<AgentTaskProgress>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum AgentStatus {
    Idle,
    Running,
    AwaitingApproval,
    AwaitingInput,
    Error,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AgentTaskProgress {
    pub done: u32,
    pub total: u32,
}

impl AgentMetadata {
    fn new(code_agent: String) -> Self {
        Self {
            source: IntelligenceSource::AgentMetadata,
            context_id: None,
            code_agent,
            session_id: None,
            session_title: None,
            project_folder: None,
            work_tree: None,
            mode: None,
            status: None,
            detail: None,
            task_list: None,
            task_progress: None,
        }
    }
}

// The outer Option distinguishes an absent/invalid key from an explicit clear.
#[derive(Default)]
struct Patch {
    code_agent: Option<Option<String>>,
    session_id: Option<Option<String>>,
    session_title: Option<Option<String>>,
    project_folder: Option<Option<String>>,
    work_tree: Option<Option<String>>,
    mode: Option<Option<String>>,
    status: Option<Option<AgentStatus>>,
    detail: Option<Option<String>>,
    task_list: Option<Option<Vec<String>>>,
    task_progress: Option<Option<AgentTaskProgress>>,
}

/// Apply one atomic v1 patch. Unknown and invalid fields do not change state.
pub(super) fn update(agent: &mut Option<AgentMetadata>, payload: &[u8]) -> bool {
    let mut patch = Patch::default();
    let mut version = "1";
    for field in payload.split(|byte| *byte == b';') {
        let Ok(field) = std::str::from_utf8(field) else {
            if field.starts_with(b"CodeAgent=")
                || field.starts_with(b"SessionId=")
                || field.starts_with(b"Version=")
            {
                return false;
            }
            continue;
        };
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key {
            "Version" => version = if value.is_empty() { "1" } else { value },
            // An invalid identity cannot turn a new declaration into a patch
            // against the previous agent. Never normalize two IDs into one.
            "CodeAgent" if value.is_empty() => patch.code_agent = Some(None),
            "CodeAgent" if token(value) => patch.code_agent = Some(Some(value.to_owned())),
            "CodeAgent" => return false,
            "SessionId" if value.is_empty() => patch.session_id = Some(None),
            "SessionId" => {
                let Some(id) = decode(value) else {
                    return false;
                };
                if display_text(id.as_bytes()) != id {
                    return false;
                }
                patch.session_id = Some(Some(id));
            }
            "SessionTitle" => parse_field(&mut patch.session_title, value, display),
            "ProjectFolder" => parse_field(&mut patch.project_folder, value, display),
            "WorkTree" => parse_field(&mut patch.work_tree, value, display),
            "Mode" => parse_field(&mut patch.mode, value, display),
            "Status" => parse_field(&mut patch.status, value, status),
            "Detail" => parse_field(&mut patch.detail, value, detail),
            "TaskList" => parse_field(&mut patch.task_list, value, task_list),
            "TaskProgress" => parse_field(&mut patch.task_progress, value, task_progress),
            // MethodResume, MethodFork and UserVar are deliberately not retained.
            _ => {}
        }
    }
    if version != "1" {
        return false;
    }
    if matches!(patch.code_agent, Some(None)) {
        return agent.take().is_some();
    }

    let code_changed = patch
        .code_agent
        .as_ref()
        .and_then(Option::as_ref)
        .is_some_and(|code| {
            agent
                .as_ref()
                .is_none_or(|current| &current.code_agent != code)
        });
    let session_changed = patch.session_id.as_ref().is_some_and(|id| {
        agent
            .as_ref()
            .is_some_and(|current| &current.session_id != id)
    });
    if code_changed || session_changed {
        let code = patch
            .code_agent
            .take()
            .flatten()
            .or_else(|| agent.as_ref().map(|current| current.code_agent.clone()));
        let Some(code) = code else { return false };
        let mut next = AgentMetadata::new(code);
        apply(&mut next, patch);
        let changed = agent.as_ref() != Some(&next);
        *agent = Some(next);
        return changed;
    }
    let Some(agent) = agent.as_mut() else {
        return false;
    };
    apply(agent, patch)
}

fn apply(agent: &mut AgentMetadata, patch: Patch) -> bool {
    let mut changed = false;
    changed |= replace(&mut agent.session_id, patch.session_id);
    changed |= replace(&mut agent.session_title, patch.session_title);
    changed |= replace(&mut agent.project_folder, patch.project_folder);
    changed |= replace(&mut agent.work_tree, patch.work_tree);
    changed |= replace(&mut agent.mode, patch.mode);
    changed |= replace(&mut agent.status, patch.status);
    changed |= replace(&mut agent.detail, patch.detail);
    changed |= replace(&mut agent.task_list, patch.task_list);
    changed |= replace(&mut agent.task_progress, patch.task_progress);
    changed
}

fn replace<T: PartialEq>(slot: &mut Option<T>, value: Option<Option<T>>) -> bool {
    let Some(value) = value else { return false };
    if *slot == value {
        return false;
    }
    *slot = value;
    true
}

fn parse_field<T>(slot: &mut Option<Option<T>>, value: &str, parse: fn(&str) -> Option<T>) {
    if value.is_empty() {
        *slot = Some(None);
    } else if let Some(value) = parse(value) {
        *slot = Some(Some(value));
    }
}

fn token(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn decode(value: &str) -> Option<String> {
    String::from_utf8(STANDARD.decode(value).ok()?).ok()
}

fn display(value: &str) -> Option<String> {
    decode(value).map(|value| display_text(value.as_bytes()))
}

fn status(value: &str) -> Option<AgentStatus> {
    Some(match value {
        "idle" => AgentStatus::Idle,
        "running" => AgentStatus::Running,
        "awaiting-approval" => AgentStatus::AwaitingApproval,
        "awaiting-input" => AgentStatus::AwaitingInput,
        "error" => AgentStatus::Error,
        "finished" => AgentStatus::Finished,
        _ => return None,
    })
}

fn detail(value: &str) -> Option<String> {
    // Decode valid base64 UTF-8 first; otherwise accept only literal stable tokens.
    display(value).or_else(|| token(value).then(|| display_text(value.as_bytes())))
}

fn task_list(value: &str) -> Option<Vec<String>> {
    let value = decode(value)?;
    if value.len() > TASK_BYTES {
        return None;
    }
    let mut tasks = Vec::new();
    for task in value.split('\n') {
        if tasks.len() == TASK_LIMIT {
            return None;
        }
        tasks.push(display_text(task.as_bytes()));
    }
    Some(tasks)
}

fn task_progress(value: &str) -> Option<AgentTaskProgress> {
    let (done, total) = value.split_once('/')?;
    if done.is_empty()
        || total.is_empty()
        || !done.bytes().all(|byte| byte.is_ascii_digit())
        || !total.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let done = done.parse().ok()?;
    let total = total.parse().ok()?;
    (total > 0 && done <= total).then_some(AgentTaskProgress { done, total })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(value: &str) -> String {
        STANDARD.encode(value)
    }

    #[test]
    fn atomic_patches_require_an_agent_and_report_effective_changes() {
        let mut agent = None;
        assert!(!update(&mut agent, b"Status=running;SessionTitle=aGVsbG8="));
        assert!(update(
            &mut agent,
            b"Status=running;CodeAgent=codex;Version=1"
        ));
        assert!(!update(&mut agent, b"CodeAgent=codex;Status=running"));
        assert!(update(
            &mut agent,
            b"Detail=before-tool-call;Status=awaiting-approval"
        ));
        let current = agent.as_ref().unwrap();
        assert_eq!(current.source, IntelligenceSource::AgentMetadata);
        assert_eq!(current.status, Some(AgentStatus::AwaitingApproval));
        assert_eq!(current.detail.as_deref(), Some("before-tool-call"));
        assert!(update(&mut agent, b"Status=;Detail="));
        assert!(!update(&mut agent, b"Status=;Detail="));
        assert_eq!(agent.as_ref().unwrap().status, None);
        assert!(update(&mut agent, b"CodeAgent=;Status=running"));
        assert_eq!(agent, None);
        assert!(!update(&mut agent, b"CodeAgent="));
    }

    #[test]
    fn identity_changes_do_not_inherit_previous_session_fields() {
        let mut agent = None;
        assert!(update(
            &mut agent,
            b"CodeAgent=codex;SessionId=YQ==;Status=running;TaskProgress=1/2;Mode=cGxhbg=="
        ));
        assert!(update(&mut agent, b"SessionId=Yg==;Detail=thinking"));
        let current = agent.as_ref().unwrap();
        assert_eq!(current.code_agent, "codex");
        assert_eq!(current.session_id.as_deref(), Some("b"));
        assert_eq!(current.status, None);
        assert_eq!(current.mode, None);
        assert_eq!(current.task_progress, None);
        assert_eq!(current.detail.as_deref(), Some("thinking"));
        assert!(update(&mut agent, b"CodeAgent=claude;Status=idle"));
        assert_eq!(agent.as_ref().unwrap().session_id, None);
        assert_eq!(agent.as_ref().unwrap().detail, None);
        assert!(update(&mut agent, b"SessionId=Yw==;SessionTitle=dGl0bGU="));
        assert!(update(&mut agent, b"SessionId="));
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
        assert!(update(&mut agent, payload.as_bytes()));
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
        assert!(!update(&mut agent, invalid.as_bytes()));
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
            b"CodeAgent=codex;SessionId=YQ==;Status=idle;Detail=thinking;TaskProgress=1/2"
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
            assert!(!update(&mut agent, payload.as_bytes()), "{payload}");
            assert_eq!(agent, original, "{payload}");
        }
        assert!(update(&mut agent, b"Version=;Status=finished"));
        assert_eq!(agent.as_ref().unwrap().status, Some(AgentStatus::Finished));
    }

    #[test]
    fn duplicate_keys_are_last_valid_write_wins() {
        let mut agent = None;
        assert!(update(&mut agent, b"CodeAgent=claude;CodeAgent=codex;Status=idle;Status=running;Status=invalid;Version=2;Version=1"));
        assert_eq!(agent.as_ref().unwrap().code_agent, "codex");
        assert_eq!(agent.as_ref().unwrap().status, Some(AgentStatus::Running));
        assert!(update(&mut agent, b"Status=error;Status="));
        assert_eq!(agent.as_ref().unwrap().status, None);
        assert!(update(
            &mut agent,
            b"CodeAgent=;CodeAgent=claude;Status=idle"
        ));
        assert_eq!(agent.as_ref().unwrap().code_agent, "claude");
    }

    #[test]
    fn task_lists_and_fractions_have_explicit_bounds() {
        let mut agent = None;
        assert!(update(
            &mut agent,
            b"CodeAgent=codex;TaskProgress=4294967295/4294967295"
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
            format!("TaskList={}", b64(&tasks)).as_bytes()
        ));
        assert!(!update(
            &mut agent,
            format!("TaskList={}", b64(&format!("{tasks}\nextra"))).as_bytes()
        ));
        assert!(!update(
            &mut agent,
            format!("TaskList={}", b64(&"x".repeat(TASK_BYTES + 1))).as_bytes()
        ));
        assert!(update(&mut agent, b"TaskList=;TaskProgress="));
        assert_eq!(agent.as_ref().unwrap().task_list, None);
        assert_eq!(agent.as_ref().unwrap().task_progress, None);
    }

    #[test]
    fn context_binding_survives_patches_but_not_identity_changes() {
        let mut agent = None;
        assert!(update(&mut agent, b"CodeAgent=codex;SessionId=YQ=="));
        assert_eq!(agent.as_ref().unwrap().context_id, None);
        agent.as_mut().unwrap().context_id = Some("terminal-context".to_owned());
        assert!(update(&mut agent, b"Status=running"));
        assert_eq!(
            agent.as_ref().unwrap().context_id.as_deref(),
            Some("terminal-context")
        );
        assert!(!update(
            &mut agent,
            b"ContextId=untrusted;UserVar:context_id=dW50cnVzdGVk"
        ));
        assert_eq!(
            agent.as_ref().unwrap().context_id.as_deref(),
            Some("terminal-context")
        );
        assert!(update(&mut agent, b"SessionId=Yg=="));
        assert_eq!(agent.as_ref().unwrap().context_id, None);
        agent.as_mut().unwrap().context_id = Some("new-context".to_owned());
        assert!(update(&mut agent, b"CodeAgent=claude"));
        assert_eq!(agent.as_ref().unwrap().context_id, None);
    }

    #[test]
    fn malformed_identity_cannot_patch_another_agent() {
        let mut agent = None;
        assert!(update(&mut agent, b"CodeAgent=custom-agent;Status=running"));
        assert!(!update(
            &mut agent,
            "CodeAgent=custom-agent\u{202e};Status=finished".as_bytes()
        ));
        assert!(!update(&mut agent, b"SessionId=bad!;Status=finished"));
        assert!(!update(&mut agent, b"CodeAgent=\xff;Status=finished"));
        assert_eq!(agent.as_ref().unwrap().status, Some(AgentStatus::Running));
    }
}
