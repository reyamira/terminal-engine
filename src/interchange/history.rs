use super::Limits;
use crate::{Result, ShellPromptKind, ShellProtocol};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Process-independent command metadata. No command lines or host clock instants.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommandObservation {
    pub id: u64,
    pub protocol: ShellProtocol,
    pub prompt_id: Option<u64>,
    pub parent_id: Option<u64>,
    pub revision: u64,
    pub start_observed: bool,
    pub end_observed: bool,
    pub boundary: Option<CommandBoundary>,
    pub exit_code: Option<i32>,
    /// Local observed start-to-end duration; absent without both markers.
    pub duration: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandBoundary {
    CommandEnd,
    PromptStart,
    ProcessExit,
    ContextExit,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PromptObservation {
    pub id: u64,
    pub protocol: ShellProtocol,
    pub revision: u64,
    pub kind: Option<ShellPromptKind>,
}

/// Retained metadata window. IDs can refer to evicted ancestor commands/prompts.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommandHistory {
    pub commands: Vec<CommandObservation>,
    pub prompts: Vec<PromptObservation>,
}

impl CommandHistory {
    pub fn capture(history: &crate::CommandHistory, limits: Limits) -> Result<Self> {
        if history.commands().len() > limits.max_commands
            || history.prompts().len() > limits.max_commands
        {
            return Err(crate::Error::invalid(
                "exchange command history limit exceeded",
            ));
        }
        let captured = Self {
            commands: history
                .commands()
                .map(|command| CommandObservation {
                    id: command.id.0,
                    protocol: command.protocol,
                    prompt_id: command.prompt_id.map(|id| id.0),
                    parent_id: command.parent_id.map(|id| id.0),
                    revision: command.revision,
                    start_observed: command.started_at.is_some(),
                    end_observed: command.ended_at.is_some(),
                    boundary: command.boundary.map(|boundary| match boundary {
                        crate::CommandBoundary::CommandEnd => CommandBoundary::CommandEnd,
                        crate::CommandBoundary::PromptStart => CommandBoundary::PromptStart,
                        crate::CommandBoundary::ProcessExit => CommandBoundary::ProcessExit,
                        crate::CommandBoundary::ContextExit => CommandBoundary::ContextExit,
                    }),
                    exit_code: command.exit_code,
                    duration: command.duration(),
                })
                .collect(),
            prompts: history
                .prompts()
                .map(|prompt| PromptObservation {
                    id: prompt.id.0,
                    protocol: prompt.protocol,
                    revision: prompt.revision,
                    kind: prompt.kind,
                })
                .collect(),
        };
        captured.validate(limits)?;
        Ok(captured)
    }

    pub(super) fn validate(&self, limits: Limits) -> Result<()> {
        if self.commands.len() > limits.max_commands || self.prompts.len() > limits.max_commands {
            return Err(crate::Error::data(
                "exchange command history limit exceeded",
            ));
        }
        let mut previous = None;
        for command in &self.commands {
            if previous.is_some_and(|id| id >= command.id)
                || (command.duration.is_some()
                    && (!command.start_observed || !command.end_observed))
                || (command.end_observed && command.boundary != Some(CommandBoundary::CommandEnd))
                || (command.exit_code.is_some()
                    && command.boundary != Some(CommandBoundary::CommandEnd))
                || command
                    .duration
                    .is_some_and(|duration| duration > limits.max_duration)
            {
                return Err(crate::Error::data("invalid exchange command observation"));
            }
            previous = Some(command.id);
        }
        if self
            .prompts
            .windows(2)
            .any(|prompts| prompts[0].id >= prompts[1].id)
        {
            return Err(crate::Error::data("exchange prompt IDs must be ordered"));
        }
        Ok(())
    }
}
