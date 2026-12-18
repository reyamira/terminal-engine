//! UniFFI descriptions of native records. These use the native values directly.
pub use terminal_engine::{
    AgentMetadata, AgentStatus, AgentTaskProgress, BellSignal, BlockedKind, CapabilityEvidence,
    CommandCompletion, ContextExit, ContextExitReason, ExecutionContext, ExecutionContextKind,
    ForegroundProcess, InputDelivery, InputDeliveryState, IntelligenceSource,
    InteractiveApplicationState, NotificationSignal, ProcessSignal, ProgramIntelligence,
    ProgramState, ProgressSignal, ProgressSignalState, ShellClickEvents, ShellClickMode,
    ShellPhase, ShellPromptKind, ShellProperties, ShellProtocol, ShellRedraw, ShellSignal,
    SignalCapabilities, TerminalIntelligence, TextSignal, automation::RevisionGuard,
};

#[uniffi::remote(Record)]
pub struct RevisionGuard {
    pub frame: Option<u64>,
    pub output: Option<u64>,
    pub signal: Option<u64>,
}

#[uniffi::remote(Enum)]
pub enum InputDeliveryState {
    Pending,
    Delivered,
    Closed,
}

#[uniffi::remote(Record)]
pub struct InputDelivery {
    pub accepted_bytes: u64,
    pub delivered_bytes: u64,
    pub state: InputDeliveryState,
}

#[uniffi::remote(Enum)]
#[non_exhaustive]
pub enum IntelligenceSource {
    ProgramStatus,
    ExecutionContext,
    AgentMetadata,
    Title,
    Cwd,
    ShellIntegration,
    VsCodeShellIntegration,
    Progress,
    Bell,
    DesktopNotification,
    Process,
    Focus,
    TerminalModes,
    Reset,
}

#[uniffi::remote(Enum)]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

#[uniffi::remote(Enum)]
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

#[uniffi::remote(Record)]
pub struct ProgramIntelligence {
    pub source: IntelligenceSource,
    pub id: String,
    pub state: ProgramState,
    pub kind: Option<BlockedKind>,
    pub progress: Option<u8>,
    pub app: String,
    pub app_inherited: bool,
    pub title: String,
    pub message: String,
    #[uniffi(default = None)]
    pub context_id: Option<String>,
}

#[uniffi::remote(Record)]
pub struct TextSignal {
    pub source: IntelligenceSource,
    pub text: String,
}

#[uniffi::remote(Enum)]
pub enum ShellPhase {
    PromptStart,
    InputStart,
    OutputStart,
    CommandEnd,
    CommandLine,
}

#[uniffi::remote(Enum)]
pub enum ShellPromptKind {
    Primary,
    Right,
    Continuation,
    Secondary,
}

#[uniffi::remote(Enum)]
#[non_exhaustive]
pub enum ShellProtocol {
    Osc133,
    Osc633,
}

#[uniffi::remote(Enum)]
pub enum ShellRedraw {
    Full,
    None,
    LastLine,
}

#[uniffi::remote(Enum)]
pub enum ShellClickMode {
    Line,
    Multiple,
    ConservativeVertical,
    SmartVertical,
}

#[uniffi::remote(Enum)]
pub enum ShellClickEvents {
    Absolute,
    Relative,
}

#[uniffi::remote(Record)]
pub struct ShellProperties {
    pub cwd: Option<String>,
    pub is_windows: Option<bool>,
    pub rich_command_detection: Option<bool>,
}

#[uniffi::remote(Record)]
pub struct ShellSignal {
    pub source: IntelligenceSource,
    pub protocol: ShellProtocol,
    pub aid: Option<String>,
    pub redraw: Option<ShellRedraw>,
    pub click_mode: Option<ShellClickMode>,
    pub special_key: Option<bool>,
    pub click_events: Option<ShellClickEvents>,
    pub phase: ShellPhase,
    pub prompt_kind: Option<ShellPromptKind>,
    pub command_reported: bool,
    pub error_reported: bool,
    pub exit_code: Option<i32>,
}

#[uniffi::remote(Enum)]
pub enum ProgressSignalState {
    Set,
    Error,
    Indeterminate,
    Pause,
}

#[uniffi::remote(Record)]
pub struct ProgressSignal {
    pub source: IntelligenceSource,
    pub state: ProgressSignalState,
    pub progress: Option<u8>,
    #[uniffi(default = None)]
    pub context_id: Option<String>,
}

#[uniffi::remote(Record)]
pub struct BellSignal {
    pub source: IntelligenceSource,
    pub count: u64,
}

#[uniffi::remote(Record)]
pub struct NotificationSignal {
    pub source: IntelligenceSource,
    pub title: String,
    pub body: String,
    pub count: u64,
}

#[uniffi::remote(Record)]
pub struct ProcessSignal {
    pub source: IntelligenceSource,
    pub exit_code: i32,
}

#[uniffi::remote(Record)]
pub struct CommandCompletion {
    pub revision: u64,
    pub exit_code: Option<i32>,
}

#[uniffi::remote(Enum)]
pub enum ExecutionContextKind {
    Boot,
    Container,
    Vm,
    Elevate,
    Chpriv,
    Subcontext,
    Remote,
    Shell,
    Command,
    App,
    Service,
    Session,
    Unknown(String),
}

#[uniffi::remote(Record)]
pub struct ExecutionContext {
    pub source: IntelligenceSource,
    pub id: String,
    pub kind: Option<ExecutionContextKind>,
    pub user: Option<String>,
    pub hostname: Option<String>,
    pub pid: Option<u64>,
    pub comm: Option<String>,
    pub cwd: Option<String>,
    pub target_host: Option<String>,
    pub target_user: Option<String>,
    pub container: Option<String>,
    pub vm: Option<String>,
    pub session_id: Option<String>,
}

#[uniffi::remote(Enum)]
pub enum ContextExitReason {
    Success,
    Failure,
    Crash,
    Interrupt,
}

#[uniffi::remote(Record)]
pub struct ContextExit {
    pub source: IntelligenceSource,
    pub context_id: String,
    pub reason: Option<ContextExitReason>,
    pub status: Option<u8>,
    pub signal: Option<String>,
}

#[uniffi::remote(Enum)]
pub enum AgentStatus {
    Idle,
    Running,
    AwaitingApproval,
    AwaitingInput,
    Error,
    Finished,
}

#[uniffi::remote(Record)]
pub struct AgentTaskProgress {
    pub done: u32,
    pub total: u32,
}

#[uniffi::remote(Record)]
pub struct AgentMetadata {
    pub source: IntelligenceSource,
    pub context_id: Option<String>,
    pub code_agent: String,
    pub session_id: Option<String>,
    pub session_title: Option<String>,
    pub project_folder: Option<String>,
    pub work_tree: Option<String>,
    pub mode: Option<String>,
    pub status: Option<AgentStatus>,
    pub detail: Option<String>,
    pub task_list: Option<Vec<String>>,
    pub task_progress: Option<AgentTaskProgress>,
    #[uniffi(default = 0)]
    pub status_revision: u64,
    #[uniffi(default = 0)]
    pub task_progress_revision: u64,
}

#[uniffi::remote(Enum)]
pub enum CapabilityEvidence {
    Unknown,
    Observed,
}

#[uniffi::remote(Record)]
pub struct SignalCapabilities {
    pub osc133: CapabilityEvidence,
    pub osc633: CapabilityEvidence,
    pub program_status: CapabilityEvidence,
    pub progress: CapabilityEvidence,
    pub execution_context: CapabilityEvidence,
    pub agent_metadata: CapabilityEvidence,
}

#[uniffi::remote(Record)]
pub struct ForegroundProcess {
    pub process_group: u32,
    pub name: String,
}

#[uniffi::remote(Record)]
pub struct InteractiveApplicationState {
    pub alternate_screen: bool,
    pub mouse_tracking: bool,
    pub bracketed_paste: bool,
    pub focus_events: bool,
    pub application_cursor_keys: bool,
    pub application_keypad: bool,
}

#[uniffi::remote(Record)]
pub struct TerminalIntelligence {
    pub revision: u64,
    pub replay: bool,
    pub programs: Vec<ProgramIntelligence>,
    pub contexts: Vec<ExecutionContext>,
    pub context_exit: Option<ContextExit>,
    pub agent: Option<AgentMetadata>,
    pub title: Option<TextSignal>,
    pub cwd: Option<TextSignal>,
    pub shell: Option<ShellSignal>,
    pub shell_properties: Option<ShellProperties>,
    pub capabilities: SignalCapabilities,
    pub last_command: Option<CommandCompletion>,
    pub progress: Option<ProgressSignal>,
    pub bell: Option<BellSignal>,
    pub notification: Option<NotificationSignal>,
    pub process: Option<ProcessSignal>,
    pub foreground: Option<ForegroundProcess>,
    #[uniffi(default = None)]
    pub application: Option<InteractiveApplicationState>,
}
