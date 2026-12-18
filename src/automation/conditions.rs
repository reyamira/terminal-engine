use super::{Condition, Error, Wait, text};
use crate::{
    BlockedKind, CapabilityEvidence, ContextExitReason, ExecutionContext, ExecutionContextKind,
    ProgramState, ProgressSignalState, Session, ShellPhase, SignalTransitionKind,
    TerminalIntelligence,
};
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Exact native terminal modes. These are not screen-content classifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TerminalMode {
    AlternateScreen,
    BracketedPaste,
    MouseTracking,
    FocusEvents,
    CursorKeys,
    KeypadKeys,
    SynchronizedOutput,
}

/// Literal structured reports from the terminal's bounded signal journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SignalCondition {
    ShellPhase(ShellPhase),
    CommandCompleted {
        exit_code: Option<i32>,
    },
    /// Match only this session-local command with explicit start and end evidence.
    IdentifiedCommandCompleted {
        command_id: u64,
        exit_code: Option<i32>,
    },
    /// A primary shell prompt marker, never a text or idle-output guess.
    FreshPrompt,
    /// OSC 9;4 reports 100 percent in the normal state. Removal is not completion.
    ProgressCompleted,
    ProgramStatus {
        id: String,
        state: ProgramState,
        #[serde(default)]
        kind: Option<BlockedKind>,
        #[serde(default)]
        progress: Option<u8>,
    },
    Progress {
        state: ProgressSignalState,
        at_least: Option<u8>,
    },
    Context {
        id: Option<String>,
        kind: Option<ExecutionContextKind>,
    },
    ContextExited {
        id: Option<String>,
        reason: Option<ContextExitReason>,
    },
    /// Explicit TAP status only. Approval and input reports do not grant permission.
    AgentStatus {
        code_agent: Option<String>,
        status: crate::AgentStatus,
    },
    /// Exact program identity and explicit report scope. None selects the root.
    ProgramInContext {
        id: String,
        context_id: Option<String>,
        state: ProgramState,
        #[serde(default)]
        kind: Option<BlockedKind>,
        #[serde(default)]
        progress: Option<u8>,
    },
    /// OSC 9;4 from one exact execution scope, not a restored ancestor report.
    ProgressInContext {
        context_id: Option<String>,
        state: ProgressSignalState,
        at_least: Option<u8>,
    },
    /// TAP task counts from one explicit scope. This does not prove task success.
    AgentTaskProgress {
        code_agent: Option<String>,
        context_id: Option<String>,
        at_least: u8,
    },
    /// Exact TAP status in an explicit scope. None selects only the root.
    AgentStatusInContext {
        code_agent: Option<String>,
        context_id: Option<String>,
        status: crate::AgentStatus,
    },
}

fn context_matches(
    context: &ExecutionContext,
    id: &Option<String>,
    kind: &Option<ExecutionContextKind>,
) -> bool {
    id.as_ref().is_none_or(|id| context.id == *id)
        && kind
            .as_ref()
            .is_none_or(|kind| context.kind.as_ref() == Some(kind))
}

impl SignalCondition {
    /// Require this current report after a signal cursor, not merely any new output.
    /// This preserves exact scope selection and unknown evidence under negation.
    pub fn current_after(self, after_revision: u64) -> Condition {
        Condition::Fresh {
            after_revision,
            condition: Box::new(Condition::SignalState(self)),
        }
    }

    fn inspect(&self, transition: &SignalTransitionKind) -> Option<bool> {
        Some(match (self, transition) {
            (Self::ShellPhase(phase), SignalTransitionKind::Shell(shell)) => shell.phase == *phase,
            (Self::CommandCompleted { exit_code }, SignalTransitionKind::Shell(shell))
                if shell.phase == ShellPhase::CommandEnd =>
            {
                exit_code.is_none_or(|code| shell.exit_code == Some(code))
            }
            (Self::FreshPrompt, SignalTransitionKind::Shell(shell))
                if shell.phase == ShellPhase::PromptStart
                    && matches!(
                        shell.prompt_kind,
                        None | Some(crate::ShellPromptKind::Primary)
                    ) =>
            {
                true
            }
            (Self::ProgressCompleted, SignalTransitionKind::Progress(Some(progress))) => {
                progress.state == ProgressSignalState::Set && progress.progress == Some(100)
            }
            (
                Self::ProgramStatus {
                    id,
                    state,
                    kind,
                    progress,
                },
                SignalTransitionKind::Program {
                    id: actual_id,
                    state: actual_state,
                    kind: actual_kind,
                    progress: actual_progress,
                    ..
                },
            ) if id == actual_id => {
                state == actual_state
                    && kind.is_none_or(|kind| *actual_kind == Some(kind))
                    && progress.is_none_or(|progress| *actual_progress == Some(progress))
            }
            (Self::ProgramStatus { id, .. }, SignalTransitionKind::ClearProgram { id: actual })
                if id == actual =>
            {
                false
            }
            (Self::Progress { state, at_least }, SignalTransitionKind::Progress(progress)) => {
                progress.as_ref().is_some_and(|progress| {
                    progress.state == *state
                        && at_least.is_none_or(|minimum| {
                            progress.progress.is_some_and(|value| value >= minimum)
                        })
                })
            }
            (Self::Context { id, kind }, SignalTransitionKind::Context { contexts, .. }) => {
                contexts
                    .iter()
                    .any(|context| context_matches(context, id, kind))
            }
            (
                Self::ContextExited { id, reason },
                SignalTransitionKind::Context {
                    exit: Some(exit), ..
                },
            ) => {
                id.as_ref().is_none_or(|id| exit.context_id == *id)
                    && reason.is_none_or(|reason| exit.reason == Some(reason))
            }
            (
                Self::AgentStatus { code_agent, status }
                | Self::AgentStatusInContext {
                    code_agent, status, ..
                },
                SignalTransitionKind::Agent(agent),
            ) => {
                let agent = agent.as_ref()?;
                let actual = agent.status?;
                if let Self::AgentStatusInContext { context_id, .. } = self
                    && agent.context_id != *context_id
                {
                    return None;
                }
                code_agent
                    .as_ref()
                    .is_none_or(|expected| *expected == agent.code_agent)
                    && actual == *status
            }
            (
                Self::ProgramInContext {
                    id,
                    context_id,
                    state,
                    kind,
                    progress,
                },
                SignalTransitionKind::Program {
                    id: actual_id,
                    context_id: actual_context,
                    state: actual_state,
                    kind: actual_kind,
                    progress: actual_progress,
                },
            ) if id == actual_id && context_id == actual_context => {
                state == actual_state
                    && kind.is_none_or(|kind| *actual_kind == Some(kind))
                    && progress.is_none_or(|progress| *actual_progress == Some(progress))
            }
            (
                Self::ProgressInContext {
                    context_id,
                    state,
                    at_least,
                },
                SignalTransitionKind::Progress(Some(progress)),
            ) if *context_id == progress.context_id => {
                progress.state == *state
                    && at_least.is_none_or(|minimum| {
                        progress.progress.is_some_and(|value| value >= minimum)
                    })
            }
            (
                Self::AgentTaskProgress {
                    code_agent,
                    context_id,
                    at_least,
                },
                SignalTransitionKind::Agent(Some(agent)),
            ) if *context_id == agent.context_id => {
                code_agent
                    .as_ref()
                    .is_none_or(|code| *code == agent.code_agent)
                    && agent.task_progress?.percent()? >= *at_least
            }
            _ => return None,
        })
    }

    fn inspect_current(&self, signals: &TerminalIntelligence) -> Option<bool> {
        Some(match self {
            Self::IdentifiedCommandCompleted { .. } => return None,
            Self::FreshPrompt => return None,
            Self::ProgressCompleted => {
                let progress = signals.progress.as_ref()?;
                progress.state == ProgressSignalState::Set && progress.progress == Some(100)
            }
            Self::ShellPhase(phase) => signals.shell.as_ref()?.phase == *phase,
            Self::CommandCompleted { exit_code } => {
                let command = signals.last_command?;
                exit_code.is_none_or(|code| command.exit_code == Some(code))
            }
            Self::ProgramStatus {
                id,
                state,
                kind,
                progress,
            } => {
                let program = signals.programs.iter().find(|program| program.id == *id)?;
                program.state == *state
                    && kind.is_none_or(|kind| program.kind == Some(kind))
                    && progress.is_none_or(|progress| program.progress == Some(progress))
            }
            Self::Progress { state, at_least } => {
                if signals.capabilities.progress != CapabilityEvidence::Observed {
                    return None;
                }
                signals.progress.as_ref().is_some_and(|progress| {
                    progress.state == *state
                        && at_least.is_none_or(|minimum| {
                            progress.progress.is_some_and(|value| value >= minimum)
                        })
                })
            }
            Self::Context { id, kind } => {
                if signals.capabilities.execution_context != CapabilityEvidence::Observed {
                    return None;
                }
                signals
                    .contexts
                    .iter()
                    .any(|context| context_matches(context, id, kind))
            }
            Self::ContextExited { id, reason } => {
                let exit = signals.context_exit.as_ref()?;
                id.as_ref().is_none_or(|id| exit.context_id == *id)
                    && reason.is_none_or(|reason| exit.reason == Some(reason))
            }
            Self::AgentStatus { code_agent, status }
            | Self::AgentStatusInContext {
                code_agent, status, ..
            } => {
                let agent = signals.agent.as_ref()?;
                agent.status?;
                if let Self::AgentStatusInContext { context_id, .. } = self
                    && agent.context_id != *context_id
                {
                    return None;
                }
                code_agent
                    .as_ref()
                    .is_none_or(|expected| *expected == agent.code_agent)
                    && agent.status == Some(*status)
            }
            Self::ProgramInContext {
                id,
                context_id,
                state,
                kind,
                progress,
            } => {
                let program = signals.program_in_context(id, context_id.as_deref())?;
                program.state == *state
                    && kind.is_none_or(|kind| program.kind == Some(kind))
                    && progress.is_none_or(|progress| program.progress == Some(progress))
            }
            Self::ProgressInContext {
                context_id,
                state,
                at_least,
            } => {
                let progress = signals.progress.as_ref()?;
                if progress.context_id != *context_id {
                    return None;
                }
                progress.state == *state
                    && at_least.is_none_or(|minimum| {
                        progress.progress.is_some_and(|value| value >= minimum)
                    })
            }
            Self::AgentTaskProgress {
                code_agent,
                context_id,
                at_least,
            } => {
                let agent = signals.agent.as_ref()?;
                if agent.context_id != *context_id {
                    return None;
                }
                code_agent
                    .as_ref()
                    .is_none_or(|code| *code == agent.code_agent)
                    && agent.task_progress?.percent()? >= *at_least
            }
        })
    }

    fn current(&self, session: &Session) -> Option<bool> {
        if matches!(self, Self::FreshPrompt) {
            return session.primary_prompt();
        }
        if let Self::IdentifiedCommandCompleted {
            command_id,
            exit_code,
        } = self
        {
            return identified_command(session, *command_id, *exit_code, None);
        }
        let mut result = None;
        session.signal_matches(|signals| {
            result = self.inspect_current(signals);
            false
        });
        result
    }

    fn after(&self, session: &Session, after_revision: u64) -> Result<Option<bool>, Error> {
        if let Self::IdentifiedCommandCompleted {
            command_id,
            exit_code,
        } = self
        {
            signal_after(session, after_revision, |_| false)?;
            return Ok(identified_command(
                session,
                *command_id,
                *exit_code,
                Some(after_revision),
            ));
        }
        observed_after(session, after_revision, |kind| {
            if matches!(
                self,
                Self::AgentStatus { .. } | Self::AgentStatusInContext { .. }
            ) && matches!(kind, SignalTransitionKind::Agent(Some(agent))
                    if agent.status_revision <= after_revision)
            {
                None
            } else if matches!(self, Self::AgentTaskProgress { .. })
                && matches!(kind, SignalTransitionKind::Agent(Some(agent))
                    if agent.task_progress_revision <= after_revision)
            {
                None
            } else {
                self.inspect(kind)
            }
        })
    }

    fn after_current(&self, session: &Session, after_revision: u64) -> Result<Option<bool>, Error> {
        if matches!(self, Self::IdentifiedCommandCompleted { .. }) {
            return self.after(session, after_revision);
        }
        if matches!(
            self,
            Self::AgentStatus { .. }
                | Self::AgentStatusInContext { .. }
                | Self::AgentTaskProgress { .. }
                | Self::Progress { .. }
                | Self::ProgressInContext { .. }
                | Self::ProgressCompleted
                | Self::ProgramStatus { .. }
                | Self::ProgramInContext { .. }
        ) {
            let mut result = Ok(None);
            session.signal_matches(|state| {
                result = observed_after(session, after_revision, |kind| {
                    // Restoring an ancestor is not a fresh report from that ancestor.
                    let same_reporter = match kind {
                        SignalTransitionKind::Program { id, context_id, .. } => state
                            .program_in_context(id, context_id.as_deref())
                            .is_some(),
                        SignalTransitionKind::ClearProgram { .. } => false,
                        SignalTransitionKind::Agent(Some(observed)) => {
                            state.agent.as_ref().is_some_and(|current| {
                                current.context_id == observed.context_id
                                    && current.code_agent == observed.code_agent
                                    && current.session_id == observed.session_id
                                    && if matches!(self, Self::AgentTaskProgress { .. }) {
                                        observed.task_progress_revision > after_revision
                                    } else {
                                        observed.status_revision > after_revision
                                    }
                            })
                        }
                        SignalTransitionKind::Progress(Some(observed)) => state
                            .progress
                            .as_ref()
                            .is_some_and(|current| current.context_id == observed.context_id),
                        SignalTransitionKind::Progress(None) => state.progress.is_none(),
                        _ => false,
                    };
                    if same_reporter {
                        self.inspect(kind)
                    } else {
                        None
                    }
                })
                .map(|observed| observed.and(self.inspect_current(state)));
                false
            });
            return result;
        }
        let current = self.current(session);
        let observed = observed_after(session, after_revision, |kind| self.inspect(kind))?;
        Ok(observed.and(current))
    }
}
/// A prompt, process exit, restored presence, or an end-only report cannot verify a command.
fn identified_command(
    session: &Session,
    id: u64,
    exit_code: Option<i32>,
    after: Option<u64>,
) -> Option<bool> {
    let command = session.command(crate::CommandId(id))?;
    command.started_at?;
    if after.is_some_and(|after| command.revision <= after) {
        return None;
    }
    match command.boundary {
        None => Some(false),
        Some(crate::CommandBoundary::CommandEnd) => match exit_code {
            Some(expected) => command.exit_code.map(|actual| actual == expected),
            None => Some(true),
        },
        _ => None,
    }
}

fn signal_after(
    session: &Session,
    after_revision: u64,
    mut predicate: impl FnMut(&SignalTransitionKind) -> bool,
) -> Result<bool, Error> {
    let result =
        session.signal_transition_matches(after_revision, |transition| predicate(&transition.kind));
    if result.gap {
        return Err(Error::SignalGap {
            after_revision,
            oldest_revision: result.oldest_revision,
        });
    }
    Ok(result.matched)
}

/// Absence of a relevant post-input observation is unknown, not false.
/// This prevents negation from turning stale state into a successful wait.
fn observed_after(
    session: &Session,
    after_revision: u64,
    mut predicate: impl FnMut(&SignalTransitionKind) -> Option<bool>,
) -> Result<Option<bool>, Error> {
    let mut observed = false;
    let matched = signal_after(session, after_revision, |kind| {
        predicate(kind).is_some_and(|matched| {
            observed = true;
            matched
        })
    })?;
    Ok(if matched {
        Some(true)
    } else {
        observed.then_some(false)
    })
}

impl Condition {
    pub(super) fn needs_text(&self) -> bool {
        match self {
            Self::VisibleText(_) => true,
            Self::All(conditions) | Self::Any(conditions) => {
                conditions.iter().any(Self::needs_text)
            }
            Self::Not(condition) | Self::Fresh { condition, .. } => condition.needs_text(),
            _ => false,
        }
    }

    pub(super) fn rebase_frame_revision(&mut self, revision: u64) {
        match self {
            Self::RevisionChanged(after) => *after = revision,
            Self::All(conditions) | Self::Any(conditions) => {
                for condition in conditions {
                    condition.rebase_frame_revision(revision);
                }
            }
            Self::Not(condition) | Self::Fresh { condition, .. } => {
                condition.rebase_frame_revision(revision)
            }
            _ => {}
        }
    }

    pub(super) fn evaluate(
        &self,
        wait: &Wait,
        session: &Session,
        now: Instant,
        next: &mut Instant,
        visible: &mut Option<String>,
    ) -> Result<bool, Error> {
        Ok(self.evaluate_known(wait, session, now, next, visible, None)? == Some(true))
    }

    fn evaluate_known(
        &self,
        wait: &Wait,
        session: &Session,
        now: Instant,
        next: &mut Instant,
        visible: &mut Option<String>,
        after_revision: Option<u64>,
    ) -> Result<Option<bool>, Error> {
        Ok(Some(match self {
            Self::All(conditions) | Self::Any(conditions) => {
                let all = matches!(self, Self::All(_));
                let mut decisive = false;
                let mut unknown = false;
                for condition in conditions {
                    // Inspect every branch so retention gaps and deadlines stay visible.
                    match condition.evaluate_known(
                        wait,
                        session,
                        now,
                        next,
                        visible,
                        after_revision,
                    )? {
                        Some(matched) if matched != all => decisive = true,
                        None => unknown = true,
                        _ => {}
                    }
                }
                if decisive {
                    !all
                } else if unknown {
                    return Ok(None);
                } else {
                    all
                }
            }
            Self::Not(condition) => {
                return Ok(condition
                    .evaluate_known(wait, session, now, next, visible, after_revision)?
                    .map(|matched| !matched));
            }
            Self::Fresh {
                after_revision: cursor,
                condition,
            } => {
                let after = after_revision.map_or(*cursor, |after| after.max(*cursor));
                let after = wait
                    .input
                    .as_ref()
                    .map_or(after, |input| after.max(input.signal_revision));
                if session.activity_revisions().1 <= after {
                    return Ok(None);
                }
                return condition.evaluate_known(wait, session, now, next, visible, Some(after));
            }
            Self::SignalAfter {
                after_revision: cursor,
                signal,
            } => {
                let after = after_revision.map_or(*cursor, |after| after.max(*cursor));
                let after = wait
                    .input
                    .as_ref()
                    .map_or(after, |input| after.max(input.signal_revision));
                return signal.after(session, after);
            }
            Self::SignalState(signal) => {
                let after = match (&wait.input, after_revision) {
                    (Some(input), Some(after)) => Some(after.max(input.signal_revision)),
                    (Some(input), None) => Some(input.signal_revision),
                    (None, after) => after,
                };
                return match after {
                    Some(after) => signal.after_current(session, after),
                    None => Ok(signal.current(session)),
                };
            }
            Self::EventAfter { cursor, kind } => {
                let cursor = wait
                    .input
                    .as_ref()
                    .map_or(*cursor, |input| (*cursor).max(input.event_cursor));
                let batch = session.events(cursor).map_err(Error::Session)?;
                if batch.gap {
                    return Err(Error::EventGap {
                        cursor,
                        oldest_sequence: batch.oldest_sequence,
                    });
                }
                if !batch
                    .events
                    .iter()
                    .any(|event| kind.as_ref().is_none_or(|kind| event.kind == kind.as_str()))
                {
                    return Ok(None);
                }
                true
            }
            Self::VisibleText(needle) => {
                let fresh = wait.input.as_ref().is_none_or(|input| {
                    session
                        .last_output_at()
                        .is_some_and(|last| last >= input.started)
                });
                if !fresh {
                    return Ok(None);
                }
                if visible.is_none() {
                    *visible = Some(
                        session
                            .read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)
                            .map_err(Error::Session)?,
                    );
                }
                let current = visible.as_deref().unwrap();
                match wait
                    .input
                    .as_ref()
                    .and_then(|input| input.visible_text.as_deref())
                {
                    Some(before) => {
                        if text::contains_fresh(before, current, needle, wait.deadline) {
                            true
                        } else if !current.contains(needle) {
                            false
                        } else {
                            return Ok(None);
                        }
                    }
                    None => current.contains(needle),
                }
            }
            Self::Idle(quiet) => {
                let mut last = session.last_output_at().unwrap_or(wait.started);
                if let Some(input) = &wait.input {
                    last = last.max(input.started);
                }
                if session.pending_output_bytes() != 0 {
                    false
                } else if let Some(due) = last.checked_add(*quiet) {
                    if now < due {
                        *next = (*next).min(due);
                    }
                    now >= due
                } else {
                    false
                }
            }
            Self::Exited => {
                session.mode() != crate::SessionMode::Replay
                    && session.automation_exit_processed()
                    && session.output_drained()
            }
            Self::RevisionChanged(after) => {
                let revision = session.revision();
                if wait
                    .input
                    .as_ref()
                    .is_some_and(|input| revision == input.revision)
                {
                    return Ok(None);
                }
                revision != *after
            }
            Self::SignalRevisionChanged(after) => {
                let revision = session.activity_revisions().1;
                if wait
                    .input
                    .as_ref()
                    .is_some_and(|input| revision == input.signal_revision)
                {
                    return Ok(None);
                }
                revision != *after
            }
            Self::Prompt => {
                let at_prompt = session.at_prompt().map_err(Error::Session)?;
                if let Some(input) = &wait.input {
                    if at_prompt && session.primary_prompt() != Some(true) {
                        return Ok(Some(false));
                    }
                    if session.prompt_start_revision() == input.prompt_revision {
                        if at_prompt
                            || !session
                                .last_output_at()
                                .is_some_and(|last| last >= input.started)
                        {
                            return Ok(None);
                        }
                    }
                } else if !at_prompt && !session.signal_matches(|signals| signals.shell.is_some()) {
                    return Ok(None);
                }
                at_prompt
            }
            Self::ShellPhase(phase) => match &wait.input {
                Some(input) => {
                    let current = session.signal_matches(|signals| {
                        signals
                            .shell
                            .as_ref()
                            .is_some_and(|shell| shell.phase == *phase)
                    });
                    return observed_after(session, input.signal_revision, |kind| match kind {
                        SignalTransitionKind::Shell(_) => Some(current),
                        _ => None,
                    });
                }
                None => {
                    if !session.signal_matches(|signals| signals.shell.is_some()) {
                        return Ok(None);
                    }
                    session.signal_matches(|signals| {
                        signals
                            .shell
                            .as_ref()
                            .is_some_and(|shell| shell.phase == *phase)
                    })
                }
            },
            Self::CommandCompleted {
                after_revision,
                exit_code,
            } => {
                let after = wait.input.as_ref().map_or(*after_revision, |input| {
                    (*after_revision).max(input.signal_revision)
                });
                let observed = observed_after(session, after, |kind| match kind {
                    SignalTransitionKind::Shell(shell) if shell.phase == ShellPhase::CommandEnd => {
                        Some(exit_code.is_none_or(|code| shell.exit_code == Some(code)))
                    }
                    _ => None,
                })?;
                return Ok(observed);
            }
            Self::ProgramStatus { id, state } => match &wait.input {
                Some(input) => {
                    let current = session.signal_matches(|signals| {
                        signals
                            .programs
                            .iter()
                            .any(|program| program.id == *id && program.state == *state)
                    });
                    return observed_after(session, input.signal_revision, |kind| match kind {
                        SignalTransitionKind::Program { id: actual, .. }
                        | SignalTransitionKind::ClearProgram { id: actual }
                            if actual == id =>
                        {
                            Some(current)
                        }
                        _ => None,
                    });
                }
                None => {
                    if !session.signal_matches(|signals| {
                        signals.programs.iter().any(|program| program.id == *id)
                    }) {
                        return Ok(None);
                    }
                    session.signal_matches(|signals| {
                        signals
                            .programs
                            .iter()
                            .any(|program| program.id == *id && program.state == *state)
                    })
                }
            },
            Self::Context { id, kind } => match &wait.input {
                Some(input) => {
                    let current = session.signal_matches(|signals| {
                        signals
                            .contexts
                            .iter()
                            .any(|context| context_matches(context, id, kind))
                    });
                    return observed_after(session, input.signal_revision, |transition| {
                        match transition {
                            SignalTransitionKind::Context { .. } => Some(current),
                            _ => None,
                        }
                    });
                }
                None => {
                    if !session.signal_matches(|signals| {
                        signals.capabilities.execution_context == CapabilityEvidence::Observed
                    }) {
                        return Ok(None);
                    }
                    session.signal_matches(|signals| {
                        signals
                            .contexts
                            .iter()
                            .any(|context| context_matches(context, id, kind))
                    })
                }
            },
            Self::Mode { mode, enabled } => {
                let actual = if *mode == TerminalMode::SynchronizedOutput {
                    session
                        .synchronized_output()
                        .map_err(Error::Session)?
                        .active
                } else {
                    let modes = session.input_modes().map_err(Error::Session)?;
                    match mode {
                        TerminalMode::AlternateScreen => modes.alternate_screen,
                        TerminalMode::BracketedPaste => modes.bracketed_paste,
                        TerminalMode::MouseTracking => modes.mouse_tracking,
                        TerminalMode::FocusEvents => modes.focus_events,
                        TerminalMode::CursorKeys => modes.cursor_keys,
                        TerminalMode::KeypadKeys => modes.keypad_keys,
                        TerminalMode::SynchronizedOutput => unreachable!(),
                    }
                };
                actual == *enabled
            }
            Self::Geometry { columns, rows } => session.geometry() == (*columns, *rows),
            Self::SynchronizedOutputReleased => {
                !session
                    .synchronized_output()
                    .map_err(Error::Session)?
                    .active
            }
        }))
    }
}
