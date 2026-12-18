use super::{
    BlockedKind, IntelligenceSource, ProgramState, ProgressSignalState, ShellClickEvents,
    ShellClickMode, ShellPhase, ShellPromptKind, ShellProtocol, ShellRedraw,
};

/// A single observation in stream order. Slices are borrowed only during `apply`.
/// The caller handles framing, cancellation, queries and terminal replies.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Event<'a> {
    /// A decoded OSC 7501 report. Empty `id` denotes the root, empty `app` inherits.
    Program {
        id: &'a [u8],
        app: &'a [u8],
        state: ProgramState,
        kind: Option<BlockedKind>,
        progress: Option<u8>,
        title: &'a [u8],
        message: &'a [u8],
    },
    /// Remove this ID and its descendants. An empty ID clears all reports.
    ClearProgram(&'a [u8]),
    /// Shell integration marker. Do not pass command lines or error text.
    Shell {
        protocol: ShellProtocol,
        aid: &'a [u8],
        redraw: Option<ShellRedraw>,
        click_mode: Option<ShellClickMode>,
        special_key: Option<bool>,
        click_events: Option<ShellClickEvents>,
        phase: ShellPhase,
        prompt_kind: Option<ShellPromptKind>,
        command_reported: bool,
        error_reported: bool,
        exit_code: Option<i32>,
    },
    /// A known OSC 633 property; values are decoded before application.
    ShellProperty {
        name: &'a [u8],
        value: &'a [u8],
    },
    /// OSC 9;4, independent of per-program progress.
    Progress {
        state: ProgressSignalState,
        progress: Option<u8>,
    },
    ClearProgress,
    Title(&'a [u8]),
    Cwd(&'a [u8]),
    Bell,
    Notification {
        title: &'a [u8],
        body: &'a [u8],
    },
    /// Complete OSC 3008 body after `3008;`, without the terminator.
    Context(&'a [u8]),
    /// Complete OSC 26 body after `26;`, without the terminator.
    Agent(&'a [u8]),
    /// Full terminal reset, not a screen erase.
    Reset,
    /// Acknowledge finished programs, bells and notifications, for example on focus.
    Acknowledge,
    /// Exit observed by the process owner, not a shell command-end report.
    Exited(i32),
}

impl Event<'_> {
    /// Origin for a change notice. This is not an authorization or trust label.
    pub fn source(&self) -> IntelligenceSource {
        use IntelligenceSource as Source;
        match self {
            Self::Program { .. } | Self::ClearProgram(_) => Source::ProgramStatus,
            Self::Shell {
                protocol: ShellProtocol::Osc633,
                ..
            }
            | Self::ShellProperty { .. } => Source::VsCodeShellIntegration,
            Self::Shell { .. } => Source::ShellIntegration,
            Self::Progress { .. } | Self::ClearProgress => Source::Progress,
            Self::Title(_) => Source::Title,
            Self::Cwd(_) => Source::Cwd,
            Self::Bell => Source::Bell,
            Self::Notification { .. } => Source::DesktopNotification,
            Self::Context(_) => Source::ExecutionContext,
            Self::Agent(_) => Source::AgentMetadata,
            Self::Reset => Source::Reset,
            Self::Acknowledge => Source::Focus,
            Self::Exited(_) => Source::Process,
        }
    }
}
