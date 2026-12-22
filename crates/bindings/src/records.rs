//! Native records shared by SDKs and Rust callers.
pub use terminal_engine::{
    AgentMetadata, AgentStatus, AgentTaskProgress, BellSignal, BlockedKind, CapabilityEvidence,
    CommandCompletion, ContextExit, ContextExitReason, ExecutionContext, ExecutionContextKind,
    ForegroundProcess, InputDelivery, InputDeliveryState, IntelligenceSource,
    InteractiveApplicationState, NotificationSignal, ProcessSignal, ProgramIntelligence,
    ProgramState, ProgressSignal, ProgressSignalState, ShellClickEvents, ShellClickMode,
    ShellPhase, ShellPromptKind, ShellProperties, ShellProtocol, ShellRedraw, ShellSignal,
    SignalCapabilities, TerminalIntelligence, TextSignal, automation::RevisionGuard,
};
