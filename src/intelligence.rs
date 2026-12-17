//! Current terminal signals. Child reports are data, not proof of work or authority.
#![forbid(unsafe_code)]

mod agent;
mod commands;
mod context;
mod event;
mod history;
#[cfg(feature = "session")]
pub(crate) mod native;
mod program;
mod signals;
mod state;
mod text;
mod timeline;

pub use agent::{AgentMetadata, AgentStatus, AgentTaskProgress};
pub use commands::{
    COMMAND_HISTORY_LIMIT, CommandBoundary, CommandHistory, CommandId, CommandRecord,
    PROMPT_HISTORY_LIMIT, PromptId, PromptRecord,
};
pub use context::{ContextExit, ContextExitReason, ExecutionContext, ExecutionContextKind};
pub use event::Event;
pub use history::{
    CapabilityEvidence, SIGNAL_HISTORY_LIMIT, SignalCapabilities, SignalMatch, SignalTransition,
    SignalTransitionBatch, SignalTransitionKind,
};
pub use program::PROGRAM_LIMIT;
use serde::{Deserialize, Serialize};
pub use signals::*;
pub use state::Intelligence;
pub use text::{DISPLAY_BYTES, display_text};
pub use timeline::{
    InteractiveApplicationState, SEMANTIC_TIMELINE_LIMIT, SemanticCommand, SemanticEvent,
    SemanticTimelineBatch, SemanticTimelineEntry,
};

/// A bounded current snapshot, independent of event retention and VT snapshots.
/// All child-provided strings remain untrusted, even after display sanitization.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TerminalIntelligence {
    /// Signal revision, independent of the journal cursor and frame revision.
    pub revision: u64,
    /// True for feed/restore sessions; their reports do not describe a live PTY.
    #[serde(default)]
    pub replay: bool,
    pub programs: Vec<ProgramIntelligence>,
    /// OSC 3008, outermost to active. Not an OS process or authorization chain.
    #[serde(default)]
    pub contexts: Vec<ExecutionContext>,
    pub context_exit: Option<ContextExit>,
    /// OSC 26 display hints, not a verified session identity or launch request.
    pub agent: Option<AgentMetadata>,
    pub title: Option<TextSignal>,
    pub cwd: Option<TextSignal>,
    pub shell: Option<ShellSignal>,
    #[serde(default)]
    pub shell_properties: Option<ShellProperties>,
    #[serde(default)]
    pub capabilities: SignalCapabilities,
    /// The latest command end survives a following prompt. A full reset clears it.
    #[serde(default)]
    pub last_command: Option<CommandCompletion>,
    /// Current native VT modes, sampled after an output batch. Not application identity.
    #[serde(default)]
    pub application: Option<InteractiveApplicationState>,
    pub progress: Option<ProgressSignal>,
    pub bell: Option<BellSignal>,
    pub notification: Option<NotificationSignal>,
    pub process: Option<ProcessSignal>,
    /// Current OS foreground group, queried on demand from a running PTY only.
    pub foreground: Option<crate::ForegroundProcess>,
}

impl TerminalIntelligence {
    /// Innermost explicit OSC 3008 scope, not an inferred foreground process.
    pub fn active_context(&self) -> Option<&ExecutionContext> {
        self.contexts.last()
    }

    /// Find an exact protocol identity, without display-text normalization.
    pub fn context(&self, id: &str) -> Option<&ExecutionContext> {
        self.contexts.iter().find(|context| context.id == id)
    }

    /// Nearest explicit remote ancestor. Host names alone do not imply remoteness.
    pub fn remote_context(&self) -> Option<&ExecutionContext> {
        self.contexts
            .iter()
            .rev()
            .find(|context| context.kind == Some(ExecutionContextKind::Remote))
    }
}

#[cfg(test)]
mod tests;
