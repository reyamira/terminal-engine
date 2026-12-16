//! Bounded shell boundaries and timing, without command lines or terminal content.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use super::{ShellPhase, ShellPromptKind, ShellProtocol, ShellSignal};

pub const COMMAND_HISTORY_LIMIT: usize = 256;
pub const PROMPT_HISTORY_LIMIT: usize = 256;

/// Session-local identity. IDs remain ordered and are never reused after a reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommandId(pub u64);

/// Session-local identity, independent of command IDs and terminal line numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PromptId(pub u64);

/// An observed boundary. Only `CommandEnd` reports command completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandBoundary {
    CommandEnd,
    PromptStart,
    ProcessExit,
}

/// Timing is local to this process, including when events come from replay.
/// Missing shell markers remain missing; process exit never supplies a command code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandRecord {
    pub id: CommandId,
    /// Protocol that supplied the first boundary for this command.
    pub protocol: ShellProtocol,
    pub prompt_id: Option<PromptId>,
    /// Revision of the latest observation affecting this record.
    pub revision: u64,
    /// Explicit output-start marker, not the start of user input.
    pub started_at: Option<Instant>,
    /// Explicit command-end marker only.
    pub ended_at: Option<Instant>,
    /// Time an explicit end, a new primary prompt, or process exit closed the record.
    pub boundary_at: Option<Instant>,
    pub boundary: Option<CommandBoundary>,
    pub exit_code: Option<i32>,
}

impl CommandRecord {
    /// Available only with explicit start and end markers in monotonic order.
    pub fn duration(&self) -> Option<Duration> {
        self.ended_at?.checked_duration_since(self.started_at?)
    }

    pub fn is_active(&self) -> bool {
        self.boundary.is_none()
    }

    /// Unknown status and inferred boundaries do not count as failures.
    pub fn failed(&self) -> bool {
        self.boundary == Some(CommandBoundary::CommandEnd)
            && self.exit_code.is_some_and(|code| code != 0)
    }
}

/// A primary prompt suitable for history navigation. Right and continuation
/// prompts are shell signals, not separate command boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromptRecord {
    pub id: PromptId,
    pub protocol: ShellProtocol,
    pub revision: u64,
    pub at: Instant,
    pub kind: Option<ShellPromptKind>,
}

/// Read-only retained metadata, oldest first. Eviction does not change IDs.
/// Records contain no command text, output, cwd, titles, or error descriptions.
#[derive(Default, Debug)]
pub struct CommandHistory {
    commands: VecDeque<CommandRecord>,
    prompts: VecDeque<PromptRecord>,
    next_command: u64,
    next_prompt: u64,
    active: Option<CommandId>,
    pending_prompt: Option<PromptId>,
}

impl CommandHistory {
    pub fn commands(&self) -> impl DoubleEndedIterator<Item = &CommandRecord> + ExactSizeIterator {
        self.commands.iter()
    }

    pub fn prompts(&self) -> impl DoubleEndedIterator<Item = &PromptRecord> + ExactSizeIterator {
        self.prompts.iter()
    }

    pub fn command(&self, id: CommandId) -> Option<&CommandRecord> {
        self.commands.iter().find(|command| command.id == id)
    }

    /// Strict predecessor, including when `id` itself was evicted.
    pub fn previous_command(&self, id: CommandId) -> Option<&CommandRecord> {
        self.commands.iter().rev().find(|command| command.id < id)
    }

    /// Strict successor, including when `id` itself was evicted.
    pub fn next_command(&self, id: CommandId) -> Option<&CommandRecord> {
        self.commands.iter().find(|command| command.id > id)
    }

    /// Previous explicit nonzero exit, excluding `id` and unknown outcomes.
    pub fn previous_failure(&self, id: CommandId) -> Option<&CommandRecord> {
        self.commands
            .iter()
            .rev()
            .find(|command| command.id < id && command.failed())
    }

    /// Next explicit nonzero exit, excluding `id` and unknown outcomes.
    pub fn next_failure(&self, id: CommandId) -> Option<&CommandRecord> {
        self.commands
            .iter()
            .find(|command| command.id > id && command.failed())
    }

    pub fn latest_command(&self) -> Option<&CommandRecord> {
        self.commands.back()
    }

    pub fn active_command(&self) -> Option<&CommandRecord> {
        self.commands
            .back()
            .filter(|command| Some(command.id) == self.active)
    }

    #[cfg(feature = "session")]
    pub(super) fn restore_active(&mut self, protocol: ShellProtocol) {
        // A checkpoint supplies presence, not a local start time or prompt.
        self.push_command(None, 0, protocol);
    }

    pub fn last_completed_command(&self) -> Option<&CommandRecord> {
        self.commands
            .iter()
            .rev()
            .find(|command| command.boundary == Some(CommandBoundary::CommandEnd))
    }

    pub fn last_failure(&self) -> Option<&CommandRecord> {
        self.commands.iter().rev().find(|command| command.failed())
    }

    pub fn prompt(&self, id: PromptId) -> Option<&PromptRecord> {
        self.prompts.iter().find(|prompt| prompt.id == id)
    }

    /// Strict predecessor, including when `id` itself was evicted.
    pub fn previous_prompt(&self, id: PromptId) -> Option<&PromptRecord> {
        self.prompts.iter().rev().find(|prompt| prompt.id < id)
    }

    /// Strict successor, including when `id` itself was evicted.
    pub fn next_prompt(&self, id: PromptId) -> Option<&PromptRecord> {
        self.prompts.iter().find(|prompt| prompt.id > id)
    }

    pub(super) fn shell(
        &mut self,
        signal: &ShellSignal,
        repeated: bool,
        revision: u64,
        at: Instant,
    ) -> bool {
        match signal.phase {
            ShellPhase::PromptStart
                if matches!(signal.prompt_kind, None | Some(ShellPromptKind::Primary)) =>
            {
                if repeated && self.active.is_none() {
                    return false;
                }
                self.close(CommandBoundary::PromptStart, None, revision, at);
                self.next_prompt = self
                    .next_prompt
                    .checked_add(1)
                    .expect("prompt IDs exhausted");
                let id = PromptId(self.next_prompt);
                if self.prompts.len() == PROMPT_HISTORY_LIMIT {
                    self.prompts.pop_front();
                }
                self.prompts.push_back(PromptRecord {
                    id,
                    protocol: signal.protocol,
                    revision,
                    at,
                    kind: signal.prompt_kind,
                });
                self.pending_prompt = Some(id);
                true
            }
            ShellPhase::OutputStart if self.active.is_none() => {
                self.push_command(Some(at), revision, signal.protocol);
                true
            }
            ShellPhase::CommandEnd => {
                if self.active.is_none() {
                    self.push_command(None, revision, signal.protocol);
                }
                self.close(CommandBoundary::CommandEnd, signal.exit_code, revision, at)
            }
            _ => false,
        }
    }

    pub(super) fn exited(&mut self, revision: u64, at: Instant) -> bool {
        self.pending_prompt = None;
        self.close(CommandBoundary::ProcessExit, None, revision, at)
    }

    pub(super) fn reset(&mut self) -> bool {
        let changed = !self.commands.is_empty() || !self.prompts.is_empty();
        self.commands.clear();
        self.prompts.clear();
        self.active = None;
        self.pending_prompt = None;
        changed
    }

    fn push_command(
        &mut self,
        started_at: Option<Instant>,
        revision: u64,
        protocol: ShellProtocol,
    ) {
        self.next_command = self
            .next_command
            .checked_add(1)
            .expect("command IDs exhausted");
        let id = CommandId(self.next_command);
        if self.commands.len() == COMMAND_HISTORY_LIMIT {
            self.commands.pop_front();
        }
        self.commands.push_back(CommandRecord {
            id,
            protocol,
            prompt_id: self.pending_prompt.take(),
            revision,
            started_at,
            ended_at: None,
            boundary_at: None,
            boundary: None,
            exit_code: None,
        });
        self.active = Some(id);
    }

    fn close(
        &mut self,
        boundary: CommandBoundary,
        exit_code: Option<i32>,
        revision: u64,
        at: Instant,
    ) -> bool {
        let Some(id) = self.active.take() else {
            return false;
        };
        let command = self
            .commands
            .back_mut()
            .expect("active command is retained");
        debug_assert_eq!(command.id, id);
        command.revision = revision;
        command.ended_at = (boundary == CommandBoundary::CommandEnd).then_some(at);
        command.boundary_at = Some(at);
        command.boundary = Some(boundary);
        command.exit_code = exit_code;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IntelligenceSource;

    fn signal(phase: ShellPhase, exit_code: Option<i32>) -> ShellSignal {
        ShellSignal {
            source: IntelligenceSource::ShellIntegration,
            protocol: super::super::ShellProtocol::Osc133,
            aid: None,
            redraw: None,
            click_mode: None,
            special_key: None,
            click_events: None,
            phase,
            prompt_kind: None,
            command_reported: false,
            error_reported: false,
            exit_code,
        }
    }

    #[test]
    fn navigation_skips_unknown_outcomes_and_survives_evicted_cursors() {
        let mut history = CommandHistory::default();
        let at = Instant::now();
        for code in [Some(3), None, Some(0), Some(-1)] {
            history.shell(&signal(ShellPhase::OutputStart, None), false, 1, at);
            history.shell(&signal(ShellPhase::CommandEnd, code), false, 2, at);
        }
        history.shell(&signal(ShellPhase::OutputStart, None), false, 3, at);
        history.exited(4, at);
        history.shell(&signal(ShellPhase::OutputStart, None), false, 5, at);
        history.shell(&signal(ShellPhase::PromptStart, None), false, 6, at);
        history.shell(&signal(ShellPhase::OutputStart, None), false, 7, at);
        assert_eq!(
            history.previous_command(CommandId(4)).unwrap().id,
            CommandId(3)
        );
        assert_eq!(history.next_command(CommandId(4)).unwrap().id, CommandId(5));
        assert_eq!(
            history.previous_failure(CommandId(4)).unwrap().id,
            CommandId(1)
        );
        assert_eq!(history.next_failure(CommandId(1)).unwrap().id, CommandId(4));
        assert_eq!(
            history.previous_failure(CommandId(8)).unwrap().id,
            CommandId(4)
        );
        assert!(history.previous_command(CommandId(1)).is_none());
        assert!(history.next_command(CommandId(7)).is_none());
        assert!(history.next_failure(CommandId(4)).is_none());

        for _ in 0..COMMAND_HISTORY_LIMIT {
            history.shell(&signal(ShellPhase::CommandEnd, Some(0)), false, 8, at);
        }
        let oldest = history.commands().next().unwrap().id;
        assert!(history.command(CommandId(1)).is_none());
        assert_eq!(history.next_command(CommandId(1)).unwrap().id, oldest);
        assert!(history.previous_command(oldest).is_none());
        assert!(history.previous_failure(CommandId(u64::MAX)).is_none());
        assert!(history.next_failure(CommandId(0)).is_none());
    }
}
