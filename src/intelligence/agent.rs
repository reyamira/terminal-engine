//! TAP OSC 26 reports are untrusted display metadata, not agent authority.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

use super::{IntelligenceSource, display_text};

pub(super) const TASK_LIMIT: usize = 256;
pub(super) const TASK_BYTES: usize = 4096;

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
    /// Signal revision of the latest explicit status report, not another metadata patch.
    #[serde(default)]
    pub status_revision: u64,
    pub detail: Option<String>,
    pub task_list: Option<Vec<String>>,
    pub task_progress: Option<AgentTaskProgress>,
    /// Latest explicit task-progress report, not a title, status or detail update.
    #[serde(default)]
    pub task_progress_revision: u64,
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

impl AgentTaskProgress {
    /// Whole reported percent, rounded down. Invalid public values remain unknown.
    pub fn percent(self) -> Option<u8> {
        (self.total > 0 && self.done <= self.total)
            .then(|| ((u64::from(self.done) * 100) / u64::from(self.total)) as u8)
    }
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
            status_revision: 0,
            detail: None,
            task_list: None,
            task_progress: None,
            task_progress_revision: 0,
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
pub(super) fn update(agent: &mut Option<AgentMetadata>, payload: &[u8], revision: u64) -> bool {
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
                if !super::text::is_display_text(&id) {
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
    let status_reported = patch.status.is_some();
    let progress_reported = patch.task_progress.is_some();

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
        if status_reported {
            next.status_revision = revision;
        }
        if progress_reported {
            next.task_progress_revision = revision;
        }
        let changed = agent.as_ref() != Some(&next);
        *agent = Some(next);
        return changed || status_reported || progress_reported;
    }
    let Some(agent) = agent.as_mut() else {
        return false;
    };
    let changed = apply(agent, patch);
    if status_reported {
        agent.status_revision = revision;
    }
    if progress_reported {
        agent.task_progress_revision = revision;
    }
    changed || status_reported || progress_reported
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
mod tests;
