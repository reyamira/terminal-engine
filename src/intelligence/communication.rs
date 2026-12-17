//! Emit explicit TAP status without executable resume methods or command arguments.
use std::fmt::Write as _;

use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::{AgentStatus, AgentTaskProgress, text::is_display_text};

/// An explicit OSC 26 patch from a cooperating application.
/// Missing fields leave existing metadata unchanged. No field grants authority.
#[derive(Clone, Copy, Debug)]
pub struct AgentReport<'a> {
    pub code_agent: &'a str,
    pub session_id: Option<&'a str>,
    pub status: Option<AgentStatus>,
    pub task_progress: Option<AgentTaskProgress>,
    pub detail: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentReportError {
    InvalidAgent,
    InvalidText,
    InvalidTaskProgress,
    TooLarge,
}

impl std::fmt::Display for AgentReportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidAgent => "agent kind must be a nonempty ASCII token",
            Self::InvalidText => "agent text must be bounded display-safe UTF-8",
            Self::InvalidTaskProgress => "task progress requires 0 <= done <= total and total > 0",
            Self::TooLarge => "OSC 26 report exceeds 16 KiB",
        })
    }
}

impl std::error::Error for AgentReportError {}

impl AgentReport<'_> {
    /// Encode one ST-terminated report. This does not send it or retain its fields.
    /// Text is base64 encoded, never interpreted as terminal control sequences.
    pub fn encode_osc26(&self) -> Result<String, AgentReportError> {
        const PREFIX: &str = "26;Version=1;CodeAgent=";
        if self.code_agent.len() > super::OSC_CONTENT_LIMIT - PREFIX.len() {
            return Err(AgentReportError::TooLarge);
        }
        if self.code_agent.is_empty()
            || !self
                .code_agent
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(AgentReportError::InvalidAgent);
        }
        let mut length = PREFIX.len() + self.code_agent.len();
        for (key, value) in [("SessionId", self.session_id), ("Detail", self.detail)] {
            if let Some(value) = value {
                if !is_display_text(value) {
                    return Err(AgentReportError::InvalidText);
                }
                length = length
                    .checked_add(
                        key.len()
                            + 2
                            + base64::encoded_len(value.len(), true)
                                .ok_or(AgentReportError::TooLarge)?,
                    )
                    .ok_or(AgentReportError::TooLarge)?;
            }
        }
        let status = self.status.map(status_name);
        if let Some(status) = status {
            length = length
                .checked_add(";Status=".len() + status.len())
                .ok_or(AgentReportError::TooLarge)?;
        }
        if let Some(progress) = self.task_progress {
            if progress.percent().is_none() {
                return Err(AgentReportError::InvalidTaskProgress);
            }
            let digits = progress.done.checked_ilog10().unwrap_or(0) as usize
                + progress.total.ilog10() as usize
                + 2;
            length = length
                .checked_add(";TaskProgress=".len() + digits + 1)
                .ok_or(AgentReportError::TooLarge)?;
        }
        if length > super::OSC_CONTENT_LIMIT {
            return Err(AgentReportError::TooLarge);
        }
        let mut output = String::with_capacity(length + 4);
        output.push_str("\x1b]");
        output.push_str(PREFIX);
        output.push_str(self.code_agent);
        for (key, value) in [("SessionId", self.session_id), ("Detail", self.detail)] {
            if let Some(value) = value {
                output.push(';');
                output.push_str(key);
                output.push('=');
                STANDARD.encode_string(value, &mut output);
            }
        }
        if let Some(status) = status {
            output.push_str(";Status=");
            output.push_str(status);
        }
        if let Some(progress) = self.task_progress {
            write!(output, ";TaskProgress={}/{}", progress.done, progress.total)
                .expect("writing to a String");
        }
        output.push_str("\x1b\\");
        Ok(output)
    }
}

fn status_name(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Idle => "idle",
        AgentStatus::Running => "running",
        AgentStatus::AwaitingApproval => "awaiting-approval",
        AgentStatus::AwaitingInput => "awaiting-input",
        AgentStatus::Error => "error",
        AgentStatus::Finished => "finished",
    }
}
