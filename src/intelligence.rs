//! Current signals and native Ghostty event conversion.
//! Child reports are data, never permission or proof of work.
use libghostty_vt::effect::{
    ProgramStatus, ProgramStatusKind, ProgramStatusState, ProgressReport, ProgressState,
    PromptKind, SemanticPrompt, SemanticPromptKind,
};
use serde::{Deserialize, Serialize};
mod state;
pub use state::*;

/// A bounded current snapshot, independent of event retention and VT snapshots.
/// All child-provided strings remain untrusted, even after display sanitization.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TerminalIntelligence {
    /// Signal revision, independent of the journal cursor and frame revision.
    pub revision: u64,
    /// True for feed/restore sessions; their reports do not describe a live PTY.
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
    /// Latest reported command completion, retained through subsequent prompts.
    #[serde(default)]
    pub last_command: Option<CommandCompletion>,
    pub progress: Option<ProgressSignal>,
    pub bell: Option<BellSignal>,
    pub notification: Option<NotificationSignal>,
    pub process: Option<ProcessSignal>,
    /// Current OS foreground group, queried on demand from a running PTY only.
    pub foreground: Option<crate::ForegroundProcess>,
}

impl From<Snapshot> for TerminalIntelligence {
    fn from(snapshot: Snapshot) -> Self {
        Self {
            revision: snapshot.revision,
            replay: false,
            programs: snapshot.programs,
            contexts: snapshot.contexts,
            context_exit: snapshot.context_exit,
            agent: snapshot.agent,
            title: snapshot.title,
            cwd: snapshot.cwd,
            shell: snapshot.shell,
            last_command: snapshot.last_command,
            progress: snapshot.progress,
            bell: snapshot.bell,
            notification: snapshot.notification,
            process: snapshot.process,
            foreground: None,
        }
    }
}

pub(crate) fn shell(event: SemanticPrompt<'_>) -> Option<Event<'_>> {
    let phase = match event.kind().ok()? {
        SemanticPromptKind::PromptStart => ShellPhase::PromptStart,
        SemanticPromptKind::InputStart => ShellPhase::InputStart,
        SemanticPromptKind::OutputStart => ShellPhase::OutputStart,
        SemanticPromptKind::CommandEnd => ShellPhase::CommandEnd,
        _ => return None,
    };
    let prompt_kind = if phase == ShellPhase::PromptStart {
        match event.prompt_kind() {
            Ok(PromptKind::Primary) => Some(ShellPromptKind::Primary),
            Ok(PromptKind::Right) => Some(ShellPromptKind::Right),
            Ok(PromptKind::Continuation) => Some(ShellPromptKind::Continuation),
            Ok(PromptKind::Secondary) => Some(ShellPromptKind::Secondary),
            _ => None,
        }
    } else {
        None
    };
    Some(Event::Shell {
        phase,
        prompt_kind,
        command_reported: !event.command().is_empty(),
        error_reported: !event.error().is_empty(),
        exit_code: event.exit_code(),
    })
}

pub(crate) fn program(report: ProgramStatus<'_>) -> Option<Event<'_>> {
    let state = match report.state().ok()? {
        ProgramStatusState::Clear => return Some(Event::ClearProgram(report.id())),
        ProgramStatusState::Idle => ProgramState::Idle,
        ProgramStatusState::Working => ProgramState::Working,
        ProgramStatusState::Done => ProgramState::Done,
        ProgramStatusState::Blocked => ProgramState::Blocked,
        ProgramStatusState::Error => ProgramState::Error,
        _ => return None,
    };
    let kind = match report.kind() {
        Ok(ProgramStatusKind::Permission) => Some(BlockedKind::Permission),
        Ok(ProgramStatusKind::Question) => Some(BlockedKind::Question),
        Ok(ProgramStatusKind::Auth) => Some(BlockedKind::Auth),
        _ => None,
    };
    Some(Event::Program {
        id: report.id(),
        app: report.app(),
        state,
        kind,
        progress: report.progress(),
        title: report.title(),
        message: report.message(),
    })
}

pub(crate) fn progress(report: ProgressReport<'_>) -> Option<Event<'_>> {
    let state = match report.state().ok()? {
        ProgressState::Remove => return Some(Event::ClearProgress),
        ProgressState::Set => ProgressSignalState::Set,
        ProgressState::Error => ProgressSignalState::Error,
        ProgressState::Indeterminate => ProgressSignalState::Indeterminate,
        ProgressState::Pause => ProgressSignalState::Pause,
        _ => return None,
    };
    Some(Event::Progress {
        state,
        progress: report.progress(),
    })
}

#[cfg(test)]
#[path = "intelligence_tests.rs"]
mod tests;
