//! Bounded shell boundaries and timing, without command lines or terminal content.
use std::{collections::VecDeque, time::Duration};
use web_time::Instant;

use super::{ShellPhase, ShellPromptKind, ShellProtocol, ShellSignal};

/// Default retained command capacity, excluding excess live scope evidence.
pub const COMMAND_HISTORY_LIMIT: usize = 256;
/// Default retained primary-prompt capacity.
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
    /// The explicitly reported shell scope ended without a command-end marker.
    ContextExit,
}

/// Timing is local to this process, including when events come from replay.
/// Missing shell markers remain missing; process exit never supplies a command code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandRecord {
    pub id: CommandId,
    /// Protocol that supplied the first boundary for this command.
    pub protocol: ShellProtocol,
    pub prompt_id: Option<PromptId>,
    /// Active command in an explicit ancestor shell. No process-tree inference.
    pub parent_id: Option<CommandId>,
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
#[derive(Debug)]
pub struct CommandHistory {
    commands: VecDeque<CommandRecord>,
    prompts: VecDeque<PromptRecord>,
    next_command: u64,
    next_prompt: u64,
    root: ShellScope,
    scopes: Vec<ShellScope>,
    command_capacity: usize,
    prompt_capacity: usize,
    // Current observation supports timeline and document consumers without history.
    latest_observation: Option<CommandRecord>,
    #[cfg(feature = "document")]
    evicted_context_exits: Vec<CommandRecord>,
}

#[derive(Default, Debug)]
struct ShellScope {
    id: Option<String>,
    active: Option<CommandId>,
    pending_prompt: Option<PromptId>,
}

impl Default for CommandHistory {
    fn default() -> Self {
        Self {
            commands: VecDeque::new(),
            prompts: VecDeque::new(),
            next_command: 0,
            next_prompt: 0,
            root: ShellScope::default(),
            scopes: Vec::new(),
            command_capacity: COMMAND_HISTORY_LIMIT,
            prompt_capacity: PROMPT_HISTORY_LIMIT,
            latest_observation: None,
            #[cfg(feature = "document")]
            evicted_context_exits: Vec::new(),
        }
    }
}

impl CommandHistory {
    #[cfg(feature = "document")]
    pub(super) fn evicted_context_exits(&self) -> &[CommandRecord] {
        &self.evicted_context_exits
    }

    pub fn command_capacity(&self) -> usize {
        self.command_capacity
    }

    pub fn prompt_capacity(&self) -> usize {
        self.prompt_capacity
    }

    pub(super) fn set_capacities(&mut self, commands: usize, prompts: usize) {
        self.command_capacity = commands;
        self.prompt_capacity = prompts;
        self.trim_commands();
        while self.prompts.len() > prompts {
            self.prompts.pop_front();
        }
        if prompts == 0 {
            self.prompts = VecDeque::new();
        }
    }

    fn trim_commands(&mut self) {
        while self.commands.len() > self.command_capacity {
            let Some(index) = self
                .commands
                .iter()
                .position(|command| !command.is_active())
            else {
                break;
            };
            self.commands.remove(index);
        }
        if self.commands.is_empty() && self.command_capacity == 0 {
            self.commands = VecDeque::new();
        }
    }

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
        self.latest_observation.as_ref()
    }

    pub fn active_command(&self) -> Option<&CommandRecord> {
        self.scope().active.and_then(|id| self.command(id))
    }

    #[cfg(feature = "session")]
    pub(super) fn restore_active(&mut self, protocol: ShellProtocol) {
        // A checkpoint supplies presence, not a local start time or prompt.
        self.push_command(None, 0, protocol);
    }

    pub fn last_completed_command(&self) -> Option<&CommandRecord> {
        self.commands
            .iter()
            .filter(|command| command.boundary == Some(CommandBoundary::CommandEnd))
            .max_by_key(|command| command.revision)
    }

    pub fn last_failure(&self) -> Option<&CommandRecord> {
        self.commands
            .iter()
            .filter(|command| command.failed())
            .max_by_key(|command| command.revision)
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
    fn scope(&self) -> &ShellScope {
        self.scopes.last().unwrap_or(&self.root)
    }

    fn scope_mut(&mut self) -> &mut ShellScope {
        self.scopes.last_mut().unwrap_or(&mut self.root)
    }

    pub(super) fn sync_contexts(
        &mut self,
        contexts: &[super::ExecutionContext],
        revision: u64,
        at: Instant,
    ) -> bool {
        #[cfg(feature = "document")]
        self.evicted_context_exits.clear();
        let mut changed = false;
        let mut common = 0;
        for context in contexts
            .iter()
            .filter(|context| context.kind == Some(super::ExecutionContextKind::Shell))
        {
            if self
                .scopes
                .get(common)
                .and_then(|scope| scope.id.as_deref())
                == Some(&context.id)
            {
                common += 1;
                continue;
            }
            while self.scopes.len() > common {
                let scope = self.scopes.pop().expect("nested shell");
                if let Some(id) = scope.active {
                    self.close_id(id, CommandBoundary::ContextExit, None, revision, at);
                }
            }
            changed = true;
            self.scopes.push(ShellScope {
                id: Some(context.id.clone()),
                ..Default::default()
            });
            common += 1;
        }
        while self.scopes.len() > common {
            let scope = self.scopes.pop().expect("nested shell");
            changed = true;
            if let Some(id) = scope.active {
                self.close_id(id, CommandBoundary::ContextExit, None, revision, at);
            }
        }
        changed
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
                if repeated && self.scope().active.is_none() {
                    return false;
                }
                self.close(CommandBoundary::PromptStart, None, revision, at);
                self.next_prompt = self
                    .next_prompt
                    .checked_add(1)
                    .expect("prompt IDs exhausted");
                let id = PromptId(self.next_prompt);
                if self.prompt_capacity != 0 {
                    if self.prompts.len() == self.prompt_capacity {
                        self.prompts.pop_front();
                    }
                    self.prompts.push_back(PromptRecord {
                        id,
                        protocol: signal.protocol,
                        revision,
                        at,
                        kind: signal.prompt_kind,
                    });
                }
                self.scope_mut().pending_prompt = Some(id);
                true
            }
            ShellPhase::OutputStart => {
                if let Some(id) = self.scope().active
                    && let Some(command) = self.commands.iter_mut().find(|command| command.id == id)
                {
                    command.revision = revision;
                    self.latest_observation = Some(*command);
                } else {
                    self.push_command(Some(at), revision, signal.protocol);
                }
                true
            }
            ShellPhase::CommandEnd => {
                if self.scope().active.is_none() {
                    self.push_command(None, revision, signal.protocol);
                }
                self.close(CommandBoundary::CommandEnd, signal.exit_code, revision, at)
            }
            _ => false,
        }
    }

    pub(super) fn exited(&mut self, revision: u64, at: Instant) -> bool {
        self.root.pending_prompt = None;
        let mut changed = false;
        if let Some(id) = self.root.active.take() {
            changed |= self.close_id(id, CommandBoundary::ProcessExit, None, revision, at);
        }
        for index in 0..self.scopes.len() {
            self.scopes[index].pending_prompt = None;
            if let Some(id) = self.scopes[index].active.take() {
                changed |= self.close_id(id, CommandBoundary::ProcessExit, None, revision, at);
            }
        }
        changed
    }

    pub(super) fn reset(&mut self) -> bool {
        let changed = !self.commands.is_empty() || !self.prompts.is_empty();
        self.commands.clear();
        self.prompts.clear();
        self.root = ShellScope::default();
        self.scopes.clear();
        self.latest_observation = None;
        #[cfg(feature = "document")]
        self.evicted_context_exits.clear();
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
        let parent_id = self
            .scopes
            .iter()
            .rev()
            .skip(1)
            .find_map(|scope| scope.active)
            .or_else(|| {
                (!self.scopes.is_empty())
                    .then_some(self.root.active)
                    .flatten()
            });
        let prompt_id = self.scope_mut().pending_prompt.take();
        self.commands.push_back(CommandRecord {
            id,
            protocol,
            prompt_id,
            parent_id,
            revision,
            started_at,
            ended_at: None,
            boundary_at: None,
            boundary: None,
            exit_code: None,
        });
        self.latest_observation = self.commands.back().copied();
        self.scope_mut().active = Some(id);
        self.trim_commands();
    }

    fn close(
        &mut self,
        boundary: CommandBoundary,
        exit_code: Option<i32>,
        revision: u64,
        at: Instant,
    ) -> bool {
        let Some(id) = self.scope_mut().active.take() else {
            return false;
        };
        self.close_id(id, boundary, exit_code, revision, at)
    }

    fn close_id(
        &mut self,
        id: CommandId,
        boundary: CommandBoundary,
        exit_code: Option<i32>,
        revision: u64,
        at: Instant,
    ) -> bool {
        let Some(command) = self.commands.iter_mut().find(|command| command.id == id) else {
            return false;
        };
        command.revision = revision;
        command.ended_at = (boundary == CommandBoundary::CommandEnd).then_some(at);
        command.boundary_at = Some(at);
        command.boundary = Some(boundary);
        command.exit_code = exit_code;
        self.latest_observation = Some(*command);
        self.trim_commands();
        // Document capture consumes this boundary independently of history retention.
        #[cfg(feature = "document")]
        if boundary == CommandBoundary::ContextExit && self.command(id).is_none() {
            self.evicted_context_exits
                .push(self.latest_observation.expect("closed command"));
        }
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
