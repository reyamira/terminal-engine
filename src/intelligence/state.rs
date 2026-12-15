use std::time::Instant;

use super::{
    CommandHistory, CommandId, CommandRecord, Event, PromptId, PromptRecord, TerminalIntelligence,
    agent, context, display_text, signals::*, text::set_text,
};

/// One session's current reports. Start a fresh instance for a new session.
#[derive(Default, Debug)]
pub struct Intelligence {
    // Program records retain explicit values in update order. Inheritance is
    // resolved only when reading, so ancestor changes cannot become stale.
    pub(super) state: TerminalIntelligence,
    commands: CommandHistory,
}

impl Intelligence {
    /// Monotonic signal revision, independent of output bytes and frame revisions.
    pub fn revision(&self) -> u64 {
        self.state.revision
    }

    pub fn command_history(&self) -> &CommandHistory {
        &self.commands
    }

    pub fn commands(&self) -> impl DoubleEndedIterator<Item = &CommandRecord> + ExactSizeIterator {
        self.commands.commands()
    }

    pub fn command(&self, id: CommandId) -> Option<&CommandRecord> {
        self.commands.command(id)
    }

    pub fn latest_command(&self) -> Option<&CommandRecord> {
        self.commands.latest_command()
    }

    pub fn active_command(&self) -> Option<&CommandRecord> {
        self.commands.active_command()
    }

    pub fn last_completed_command(&self) -> Option<&CommandRecord> {
        self.commands.last_completed_command()
    }

    pub fn last_failure(&self) -> Option<&CommandRecord> {
        self.commands.last_failure()
    }

    pub fn prompts(&self) -> impl DoubleEndedIterator<Item = &PromptRecord> + ExactSizeIterator {
        self.commands.prompts()
    }

    pub fn prompt(&self, id: PromptId) -> Option<&PromptRecord> {
        self.commands.prompt(id)
    }

    pub fn previous_prompt(&self, id: PromptId) -> Option<&PromptRecord> {
        self.commands.previous_prompt(id)
    }

    pub fn next_prompt(&self, id: PromptId) -> Option<&PromptRecord> {
        self.commands.next_prompt(id)
    }

    /// Apply one event and return whether the visible state changed. Each explicit
    /// command end is a distinct observation, even if the exit code repeats.
    pub fn apply(&mut self, event: Event<'_>) -> bool {
        self.apply_with_clock(event, Instant::now)
    }

    /// Apply an observation with a caller-supplied monotonic timestamp.
    /// Replay timestamps describe event delivery, not the original execution.
    pub fn apply_at(&mut self, event: Event<'_>, at: Instant) -> bool {
        self.apply_with_clock(event, || at)
    }

    fn apply_with_clock(&mut self, event: Event<'_>, now: impl FnOnce() -> Instant) -> bool {
        let changed = match event {
            Event::Program { .. } => self.program(event),
            Event::ClearProgram(id) => self.clear_program(id),
            Event::Shell {
                phase,
                prompt_kind,
                command_reported,
                error_reported,
                exit_code,
            } => self.shell(
                ShellSignal {
                    source: IntelligenceSource::ShellIntegration,
                    phase,
                    prompt_kind,
                    command_reported,
                    error_reported,
                    exit_code,
                },
                now(),
            ),
            Event::Progress { state, progress } => self.progress(Some(ProgressSignal {
                source: IntelligenceSource::Progress,
                state,
                progress,
            })),
            Event::ClearProgress => self.progress(None),
            Event::Title(bytes) => {
                set_text(&mut self.state.title, IntelligenceSource::Title, bytes)
            }
            Event::Cwd(bytes) => set_text(&mut self.state.cwd, IntelligenceSource::Cwd, bytes),
            Event::Bell => self.bell(),
            Event::Notification { title, body } => self.notification(title, body),
            Event::Context(body) => body.len() <= 16 * 1024 && self.context(body),
            Event::Agent(body) => body.len() <= 16 * 1024 && self.agent(body),
            Event::Reset => self.reset(),
            Event::Acknowledge => self.acknowledge(),
            Event::Exited(code) => self.exited(code, now()),
        };
        if changed {
            self.state.revision = self.state.revision.saturating_add(1);
        }
        changed
    }

    /// Produce an owned snapshot, sorting programs by ID and resolving inherited names.
    /// Only sessions can supply replay status and a foreground process.
    pub fn snapshot(&self) -> TerminalIntelligence {
        let mut state = self.state.clone();
        for record in &mut state.programs {
            if !record.app.is_empty() || record.id.is_empty() {
                continue;
            }
            let mut ancestor = record.id.as_str();
            loop {
                ancestor = ancestor.rsplit_once('/').map_or("", |(parent, _)| parent);
                if let Some(parent) = self
                    .state
                    .programs
                    .iter()
                    .find(|item| item.id == ancestor && !item.app.is_empty())
                {
                    record.app.clone_from(&parent.app);
                    record.app_inherited = true;
                    break;
                }
                if ancestor.is_empty() {
                    break;
                }
            }
        }
        state.programs.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        state
    }

    fn context(&mut self, payload: &[u8]) -> bool {
        let state = &mut self.state;
        if !context::update(&mut state.contexts, payload, &mut state.context_exit) {
            return false;
        }
        // Starting a nested tool does not end its parent agent. Closing the
        // reporting scope (including an implicit subtree close) does.
        if let Some(id) = state
            .agent
            .as_ref()
            .and_then(|agent| agent.context_id.as_ref())
            && !state.contexts.iter().any(|context| context.id == *id)
        {
            state.agent = None;
        }
        true
    }

    fn agent(&mut self, payload: &[u8]) -> bool {
        let active = self.state.contexts.last().map(|context| &context.id);
        let current = &mut self.state.agent;
        if current
            .as_ref()
            .is_some_and(|agent| agent.context_id.as_ref() != active)
        {
            // A child cannot patch the parent's report. Require a fresh identity.
            let mut fresh = None;
            if !agent::update(&mut fresh, payload) {
                return false;
            }
            *current = fresh;
        } else if !agent::update(current, payload) {
            return false;
        }
        if let Some(agent) = current
            && agent.context_id.is_none()
        {
            agent.context_id = active.cloned();
        }
        true
    }

    fn clear_active_programs(&mut self) -> bool {
        self.retain_programs(|record| {
            matches!(record.state, ProgramState::Done | ProgramState::Error)
        })
    }

    fn shell(&mut self, next: ShellSignal, at: Instant) -> bool {
        let repeated = self.state.shell.as_ref() == Some(&next);
        let history =
            self.commands
                .shell(&next, repeated, self.state.revision.saturating_add(1), at);
        let boundary = matches!(next.phase, ShellPhase::PromptStart | ShellPhase::CommandEnd);
        let completed = next.phase == ShellPhase::CommandEnd;
        if completed {
            self.state.last_command = Some(CommandCompletion {
                revision: self.state.revision.saturating_add(1),
                exit_code: next.exit_code,
            });
        }
        let changed = completed || !repeated || history;
        self.state.shell = Some(next);
        if !boundary {
            return changed;
        }
        let programs = self.clear_active_programs();
        // A nested shell's prompt or command end cannot retire its parent agent.
        let active = self.state.contexts.last().map(|context| &context.id);
        let agent = self
            .state
            .agent
            .take_if(|agent| agent.context_id.as_ref() == active);
        changed || programs || agent.is_some()
    }

    fn progress(&mut self, next: Option<ProgressSignal>) -> bool {
        let changed = self.state.progress != next;
        self.state.progress = next;
        changed
    }

    fn bell(&mut self) -> bool {
        let count = self
            .state
            .bell
            .as_ref()
            .map_or(1, |bell| bell.count.saturating_add(1));
        let next = BellSignal {
            source: IntelligenceSource::Bell,
            count,
        };
        let changed = self.state.bell.as_ref() != Some(&next);
        self.state.bell = Some(next);
        changed
    }

    fn notification(&mut self, title: &[u8], body: &[u8]) -> bool {
        let count = self
            .state
            .notification
            .as_ref()
            .map_or(1, |notification| notification.count.saturating_add(1));
        let next = NotificationSignal {
            source: IntelligenceSource::DesktopNotification,
            title: display_text(title),
            body: display_text(body),
            count,
        };
        let changed = self.state.notification.as_ref() != Some(&next);
        self.state.notification = Some(next);
        changed
    }

    fn exited(&mut self, exit_code: i32, at: Instant) -> bool {
        let history = self
            .commands
            .exited(self.state.revision.saturating_add(1), at);
        let next = ProcessSignal {
            source: IntelligenceSource::Process,
            exit_code,
        };
        let changed = self.state.process.as_ref() != Some(&next);
        self.state.process = Some(next);
        let programs = self.clear_active_programs();
        let agent = self.state.agent.take();
        let had_context = !self.state.contexts.is_empty();
        self.state.contexts.clear();
        changed || programs || agent.is_some() || had_context || history
    }

    fn acknowledge(&mut self) -> bool {
        let cleared = self.retain_programs(|record| {
            !matches!(record.state, ProgramState::Done | ProgramState::Error)
        });
        let bell = self.state.bell.take().is_some();
        let notification = self.state.notification.take().is_some();
        cleared || bell || notification
    }

    fn reset(&mut self) -> bool {
        let history = self.commands.reset();
        let changed = !self.state.programs.is_empty()
            || self.state.title.is_some()
            || self.state.cwd.is_some()
            || self.state.shell.is_some()
            || self.state.last_command.is_some()
            || self.state.progress.is_some()
            || self.state.bell.is_some()
            || self.state.notification.is_some()
            || self.state.agent.is_some()
            || history;
        self.state = TerminalIntelligence {
            revision: self.state.revision,
            process: self.state.process.take(),
            // UAPI contexts survive ordinary terminal resets, including RIS.
            contexts: std::mem::take(&mut self.state.contexts),
            context_exit: self.state.context_exit.take(),
            ..TerminalIntelligence::default()
        };
        changed
    }
}
