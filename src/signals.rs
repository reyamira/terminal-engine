//! Current signals and their provenance. All program-supplied fields are untrusted.
use crate::{AgentMetadata, ContextExit, ExecutionContext};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum IntelligenceSource {
    ProgramStatus,
    ExecutionContext,
    AgentMetadata,
    Title,
    Cwd,
    ShellIntegration,
    Progress,
    Bell,
    DesktopNotification,
    Process,
    Focus,
    Reset,
}

/// Literal program claims from OSC 7501, not verified agent or process state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProgramIntelligence {
    pub source: IntelligenceSource,
    /// Empty identifies the root; slash-separated ids identify descendants.
    pub id: String,
    pub state: ProgramState,
    pub kind: Option<BlockedKind>,
    pub progress: Option<u8>,
    /// Effective app, dynamically inherited from the nearest explicit ancestor.
    pub app: String,
    pub app_inherited: bool,
    pub title: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TextSignal {
    pub source: IntelligenceSource,
    /// Sanitized, untrusted display text; never markup or a path to act on.
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ShellPhase {
    PromptStart,
    InputStart,
    OutputStart,
    CommandEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ShellPromptKind {
    Primary,
    Right,
    Continuation,
    Secondary,
}

/// Latest native shell event. Missing or repeated steps are valid.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ShellSignal {
    pub source: IntelligenceSource,
    pub phase: ShellPhase,
    pub prompt_kind: Option<ShellPromptKind>,
    /// Presence only: command lines and shell error text can contain secrets.
    pub command_reported: bool,
    pub error_reported: bool,
    /// Only the latest event's reported code; never inferred from output.
    pub exit_code: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProgressSignalState {
    Set,
    Error,
    Indeterminate,
    Pause,
}

/// OSC 9;4 progress, independent of OSC 7501 program claims.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProgressSignal {
    pub source: IntelligenceSource,
    pub state: ProgressSignalState,
    pub progress: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BellSignal {
    pub source: IntelligenceSource,
    /// Bells since the last focus acknowledgment or reset, saturating at u64::MAX.
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NotificationSignal {
    pub source: IntelligenceSource,
    pub title: String,
    pub body: String,
    /// Notifications since the last focus acknowledgment or reset.
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProcessSignal {
    pub source: IntelligenceSource,
    /// Actual PTY child exit, not a shell integration command exit.
    pub exit_code: i32,
}

/// An explicit command-end report, retained independently of the current prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CommandCompletion {
    /// Snapshot revision at the command-end boundary, not a command identifier.
    pub revision: u64,
    /// None if the shell did not supply an exit code.
    pub exit_code: Option<i32>,
}

/// Current state, independent of terminal history, painting and event delivery.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Snapshot {
    /// Signal revision, independent of the journal cursor and frame revision.
    pub revision: u64,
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
    /// The latest command end survives a following prompt. A full reset clears it.
    pub last_command: Option<CommandCompletion>,
    pub progress: Option<ProgressSignal>,
    pub bell: Option<BellSignal>,
    pub notification: Option<NotificationSignal>,
    pub process: Option<ProcessSignal>,
}
