//! Opt-in structured history. Retention never captures command text or output bytes.
use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use super::{
    CommandHistory, IntelligenceSource, NotificationSignal, ProgramIntelligence, ShellPhase,
    ShellPromptKind, SignalTransition, SignalTransitionKind, TerminalIntelligence, TextSignal,
};

/// Explicit application-negotiated VT modes, not an application classification.
/// These flags cannot establish identity, readiness, or a need for user input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InteractiveApplicationState {
    pub alternate_screen: bool,
    pub mouse_tracking: bool,
    pub bracketed_paste: bool,
    pub focus_events: bool,
    pub application_cursor_keys: bool,
    pub application_keypad: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SemanticCommand {
    pub id: u64,
    pub prompt_id: Option<u64>,
    /// Active command in an explicitly reported ancestor shell, never inferred from text.
    #[serde(default)]
    pub parent_id: Option<u64>,
    /// An explicit output-start was observed. End-only reports remain unverified.
    pub start_observed: bool,
    /// Only a shell command-end report proves completion, not prompt or process exit.
    pub completion_observed: bool,
    pub exit_code: Option<i32>,
}

impl From<&super::CommandRecord> for SemanticCommand {
    fn from(command: &super::CommandRecord) -> Self {
        Self {
            id: command.id.0,
            prompt_id: command.prompt_id.map(|id| id.0),
            parent_id: command.parent_id.map(|id| id.0),
            start_observed: command.started_at.is_some(),
            completion_observed: command.boundary == Some(super::CommandBoundary::CommandEnd),
            exit_code: command.exit_code,
        }
    }
}

/// One sourced observation. Child reports remain untrusted data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SemanticTimelineEntry {
    /// Timeline cursor, independent of signal and frame revisions.
    pub revision: u64,
    pub signal_revision: u64,
    pub source: IntelligenceSource,
    /// Innermost explicitly reported execution scope at this observation.
    pub context_id: Option<String>,
    pub command: Option<SemanticCommand>,
    pub prompt_id: Option<u64>,
    pub event: SemanticEvent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case", tag = "type", content = "data")]
#[non_exhaustive]
pub enum SemanticEvent {
    /// Existing native OSC observations, including task and execution-context reports.
    Signal(SignalTransitionKind),
    Program(ProgramIntelligence),
    Cwd(Option<TextSignal>),
    Title(Option<TextSignal>),
    Notification(Option<NotificationSignal>),
    InteractiveApplication(InteractiveApplicationState),
    /// Host lifecycle at capture activation. Replay never denotes a running child.
    Process {
        mode: crate::SessionMode,
        exit_code: Option<i32>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SemanticTimelineBatch {
    pub entries: Vec<SemanticTimelineEntry>,
    pub next_revision: u64,
    pub oldest_revision: u64,
    /// Observations were disabled, evicted, or cleared after the supplied cursor.
    pub gap: bool,
    pub enabled: bool,
}

#[derive(Debug, Default)]
pub(super) struct SemanticTimeline {
    entries: VecDeque<SemanticTimelineEntry>,
    capacity: usize,
    revision: u64,
    lost_through: u64,
}

impl SemanticTimeline {
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn set_capacity(&mut self, capacity: usize) {
        let was_enabled = self.capacity != 0;
        self.capacity = capacity;
        while self.entries.len() > self.capacity {
            self.lost_through = self.entries.pop_front().expect("retained entry").revision;
        }
        if self.capacity == 0 {
            // Release retained child strings when the caller opts out.
            self.entries = VecDeque::new();
            if was_enabled {
                self.revision = self.revision.saturating_add(1);
            }
            self.lost_through = self.revision;
        }
    }

    pub fn after(&self, after: u64) -> SemanticTimelineBatch {
        self.after_bounded(after, usize::MAX)
    }

    pub fn after_bounded(&self, after: u64, limit: usize) -> SemanticTimelineBatch {
        let mut retained = self.entries.iter().filter(|entry| entry.revision > after);
        let entries: Vec<_> = retained.by_ref().take(limit).cloned().collect();
        // A zero-sized read inspects metadata without cloning retained reports.
        let next_revision = if limit != 0 && retained.next().is_some() {
            entries.last().expect("nonempty limited page").revision
        } else {
            self.revision
        };
        SemanticTimelineBatch {
            entries,
            next_revision,
            oldest_revision: self
                .entries
                .front()
                .map_or(self.revision.saturating_add(1), |entry| entry.revision),
            gap: after < self.lost_through,
            enabled: self.capacity != 0,
        }
    }

    /// Advance a disabled capture without constructing a report.
    pub fn omit(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.lost_through = self.revision;
    }

    fn next(&mut self) -> bool {
        self.revision = self.revision.saturating_add(1);
        if self.capacity == 0 {
            self.lost_through = self.revision;
            return false;
        }
        if self.entries.len() == self.capacity {
            self.lost_through = self.entries.pop_front().expect("retained entry").revision;
        }
        true
    }

    pub fn observe(
        &mut self,
        signal: &SignalTransition,
        state: &TerminalIntelligence,
        commands: &CommandHistory,
    ) {
        if !self.next() {
            return;
        }
        let event = match &signal.kind {
            SignalTransitionKind::Program { id, .. } => state
                .programs
                .iter()
                .find(|program| program.id == *id)
                .map(|program| {
                    let mut program = program.clone();
                    super::program::resolve_application(&mut program, &state.programs);
                    SemanticEvent::Program(program)
                })
                .unwrap_or_else(|| SemanticEvent::Signal(signal.kind.clone())),
            SignalTransitionKind::Cwd => SemanticEvent::Cwd(state.cwd.clone()),
            SignalTransitionKind::Title => SemanticEvent::Title(state.title.clone()),
            SignalTransitionKind::Notification => {
                SemanticEvent::Notification(state.notification.clone())
            }
            SignalTransitionKind::InteractiveApplication(application) => {
                SemanticEvent::InteractiveApplication(*application)
            }
            _ => SemanticEvent::Signal(signal.kind.clone()),
        };
        let command = commands
            .latest_command()
            .filter(|command| command.revision == signal.revision)
            .or_else(|| commands.active_command())
            .map(SemanticCommand::from);
        let prompt_id = match &signal.kind {
            SignalTransitionKind::Shell(shell)
                if shell.phase == ShellPhase::PromptStart
                    && matches!(shell.prompt_kind, None | Some(ShellPromptKind::Primary)) =>
            {
                commands
                    .prompts()
                    .next_back()
                    .filter(|prompt| prompt.revision == signal.revision)
                    .map(|prompt| prompt.id.0)
            }
            _ => None,
        };
        self.entries.push_back(SemanticTimelineEntry {
            revision: self.revision,
            signal_revision: signal.revision,
            source: signal.source,
            context_id: state.contexts.last().map(|context| context.id.clone()),
            command,
            prompt_id,
            event,
        });
    }

    pub fn host(
        &mut self,
        source: IntelligenceSource,
        event: SemanticEvent,
        state: &TerminalIntelligence,
    ) {
        if !self.next() {
            return;
        }
        self.entries.push_back(SemanticTimelineEntry {
            revision: self.revision,
            signal_revision: state.revision,
            source,
            context_id: state.contexts.last().map(|context| context.id.clone()),
            command: None,
            prompt_id: None,
            event,
        });
    }
}
