//! Translate Ghostty reports into borrowed events before updating session state.
use super::{BlockedKind, Event, ProgramState, ProgressSignalState, ShellPhase, ShellPromptKind};
use libghostty_vt::effect::{
    ProgramStatus, ProgramStatusKind, ProgramStatusState, ProgressReport, ProgressState,
    PromptKind, SemanticPrompt, SemanticPromptKind,
};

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
