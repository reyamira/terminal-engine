//! Native semantic evidence shared by local and remote generated clients.
use crate::*;
pub use terminal_engine::{
    SemanticCommand, SemanticEvent, SemanticTimelineBatch, SemanticTimelineEntry, SessionMode,
    SignalTransitionKind,
};

#[uniffi::remote(Record)]
pub struct SemanticCommand {
    pub id: u64,
    pub prompt_id: Option<u64>,
    pub parent_id: Option<u64>,
    pub start_observed: bool,
    pub completion_observed: bool,
    pub exit_code: Option<i32>,
}

#[uniffi::remote(Record)]
pub struct SemanticTimelineEntry {
    pub revision: u64,
    pub signal_revision: u64,
    pub source: IntelligenceSource,
    pub context_id: Option<String>,
    pub command: Option<SemanticCommand>,
    pub prompt_id: Option<u64>,
    pub event: SemanticEvent,
}

#[uniffi::remote(Record)]
pub struct SemanticTimelineBatch {
    pub entries: Vec<SemanticTimelineEntry>,
    pub next_revision: u64,
    pub oldest_revision: u64,
    pub gap: bool,
    pub enabled: bool,
}

#[uniffi::remote(Enum)]
pub enum SessionMode {
    Owned,
    Attached,
    Replay,
}

#[uniffi::remote(Enum)]
#[non_exhaustive]
pub enum SemanticEvent {
    Signal(SignalTransitionKind),
    Program(ProgramIntelligence),
    Cwd(Option<TextSignal>),
    Title(Option<TextSignal>),
    Notification(Option<NotificationSignal>),
    InteractiveApplication(InteractiveApplicationState),
    Process {
        mode: SessionMode,
        exit_code: Option<i32>,
    },
}

#[uniffi::remote(Enum)]
#[non_exhaustive]
pub enum SignalTransitionKind {
    Program {
        id: String,
        state: ProgramState,
        kind: Option<BlockedKind>,
        progress: Option<u8>,
        context_id: Option<String>,
    },
    ClearProgram {
        id: String,
    },
    Shell(ShellSignal),
    Progress(Option<ProgressSignal>),
    ShellProperty(ShellProperties),
    Context {
        contexts: Vec<ExecutionContext>,
        exit: Option<ContextExit>,
    },
    Agent(Option<AgentMetadata>),
    Reset,
    Acknowledge,
    Exited(i32),
    Title,
    Cwd,
    Bell,
    Notification,
    InteractiveApplication(InteractiveApplicationState),
}
