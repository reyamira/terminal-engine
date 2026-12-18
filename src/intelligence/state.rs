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
    signals: super::history::SignalHistory,
    timeline: super::timeline::SemanticTimeline,
    // Input markers carry primary evidence only within the same shell protocol.
    primary_prompt: Option<ShellProtocol>,
    // At most one report per live ancestor, bounded by the context depth.
    suspended_agents: Vec<super::AgentMetadata>,
    // One progress report per explicit scope, including the root.
    progress_reports: Vec<ProgressSignal>,
}

impl Intelligence {
    /// Create independent history with host-selected retention budgets.
    pub fn with_retention_policy(policy: super::IntelligenceRetention) -> Self {
        let mut intelligence = Self::default();
        intelligence.set_retention_policy(policy);
        intelligence
    }

    /// Apply retention budgets immediately without changing capture consent.
    /// Shrinking evicts old entries. Live command evidence survives until closure.
    pub fn set_retention_policy(&mut self, policy: super::IntelligenceRetention) {
        self.commands
            .set_capacities(policy.command_capacity, policy.prompt_capacity);
        self.signals.set_capacity(policy.signal_capacity);
        self.set_semantic_timeline_capacity(policy.timeline_capacity);
    }

    /// Effective capacities. Active commands can exceed the command budget.
    pub fn retention_policy(&self) -> super::IntelligenceRetention {
        super::IntelligenceRetention {
            command_capacity: self.commands.command_capacity(),
            prompt_capacity: self.commands.prompt_capacity(),
            signal_capacity: self.signals.capacity(),
            timeline_capacity: self.timeline.capacity(),
        }
    }

    /// Borrow session-lifetime protocol evidence without allocating a snapshot.
    pub fn capabilities(&self) -> &super::SignalCapabilities {
        &self.state.capabilities
    }

    /// Opt in to bounded semantic retention. Zero disables and releases stored data.
    /// Increasing capacity does not recover previously omitted observations.
    pub fn set_semantic_timeline_capacity(&mut self, capacity: usize) {
        let was_enabled = self.timeline.capacity() != 0;
        self.timeline.set_capacity(capacity);
        if !was_enabled
            && self.timeline.capacity() != 0
            && let Some(application) = self.state.application
        {
            self.timeline.host(
                IntelligenceSource::TerminalModes,
                super::SemanticEvent::InteractiveApplication(application),
                &self.state,
            );
        }
    }

    pub fn semantic_timeline_capacity(&self) -> usize {
        self.timeline.capacity()
    }

    pub fn semantic_timeline(&self, after: u64) -> super::SemanticTimelineBatch {
        self.timeline.after(after)
    }

    /// Read at most `limit` observations. Continue from the returned `next_revision`.
    /// Zero reads current retention metadata without copying observations.
    pub fn semantic_timeline_bounded(
        &self,
        after: u64,
        limit: usize,
    ) -> super::SemanticTimelineBatch {
        self.timeline.after_bounded(after, limit)
    }

    /// Record explicit VT modes only. This does not infer what application is running.
    pub fn observe_application_state(&mut self, application: super::InteractiveApplicationState) {
        if self.state.application == Some(application) {
            return;
        }
        self.state.application = Some(application);
        self.state.revision = self.state.revision.saturating_add(1);
        let observation = super::SignalTransition {
            revision: self.state.revision,
            source: IntelligenceSource::TerminalModes,
            kind: super::SignalTransitionKind::InteractiveApplication(application),
        };
        self.timeline
            .observe(&observation, &self.state, &self.commands);
        self.signals.push_observation(observation);
    }

    /// Supply host lifecycle evidence when capture starts, not a child process claim.
    pub fn observe_process_state(&mut self, mode: crate::SessionMode, exit_code: Option<i32>) {
        if self.timeline.capacity() != 0 {
            self.timeline.host(
                IntelligenceSource::Process,
                super::SemanticEvent::Process { mode, exit_code },
                &self.state,
            );
        }
    }

    /// Monotonic signal revision, independent of output bytes and frame revisions.
    pub fn revision(&self) -> u64 {
        self.state.revision
    }

    pub fn command_history(&self) -> &CommandHistory {
        &self.commands
    }

    pub fn signal_transitions(&self, after: u64) -> super::SignalTransitionBatch {
        self.signals.after(after, self.state.revision)
    }

    pub fn signal_transition_matches(
        &self,
        after: u64,
        predicate: impl FnMut(&super::SignalTransition) -> bool,
    ) -> super::SignalMatch {
        self.signals.matches(after, self.state.revision, predicate)
    }

    /// Inspect explicit current reports without copying or resolving inherited names.
    pub fn signal_matches(&self, predicate: impl FnOnce(&TerminalIntelligence) -> bool) -> bool {
        predicate(&self.state)
    }

    pub fn shell_signal(&self) -> Option<&ShellSignal> {
        self.state.shell.as_ref()
    }

    #[cfg(feature = "automation")]
    pub(crate) fn primary_prompt(&self) -> Option<bool> {
        self.state
            .shell
            .as_ref()
            .map(|_| self.primary_prompt.is_some())
    }

    /// Current or suspended report for an exact context; `None` selects the root.
    /// A nested report cannot overwrite its ancestor's metadata.
    pub fn agent_in_context(&self, id: Option<&str>) -> Option<&super::AgentMetadata> {
        self.state
            .agent
            .iter()
            .chain(self.suspended_agents.iter().rev())
            .find(|agent| agent.context_id.as_deref() == id)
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

    #[cfg(feature = "document")]
    pub(crate) fn evicted_context_exits(&self) -> &[CommandRecord] {
        self.commands.evicted_context_exits()
    }

    pub fn active_command(&self) -> Option<&CommandRecord> {
        self.commands.active_command()
    }

    #[cfg(feature = "session")]
    pub(crate) fn restore_active_command(&mut self, protocol: ShellProtocol) {
        self.commands.restore_active(protocol);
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

    /// Apply one observation and report a signal revision change. Accepted shell,
    /// program, progress and reset reports remain observable when their fields repeat.
    pub fn apply(&mut self, event: Event<'_>) -> bool {
        self.apply_with_clock(event, Instant::now)
    }

    /// Apply an observation with a caller-supplied monotonic timestamp.
    /// Replay timestamps describe event delivery, not the original execution.
    pub fn apply_at(&mut self, event: Event<'_>, at: Instant) -> bool {
        self.apply_with_clock(event, || at)
    }

    fn apply_with_clock(&mut self, event: Event<'_>, now: impl FnOnce() -> Instant) -> bool {
        let mut context_exit_reported = false;
        let changed = match event {
            Event::Program { .. } => self.program(event),
            Event::ClearProgram(id) => self.clear_program(id),
            Event::Shell {
                protocol,
                aid,
                redraw,
                click_mode,
                special_key,
                click_events,
                phase,
                prompt_kind,
                command_reported,
                error_reported,
                exit_code,
            } => self.shell(
                ShellSignal {
                    source: event.source(),
                    protocol,
                    aid: (!aid.is_empty()).then(|| display_text(aid)),
                    redraw,
                    click_mode,
                    special_key,
                    click_events,
                    phase,
                    prompt_kind,
                    command_reported,
                    error_reported,
                    exit_code,
                },
                now(),
            ),
            Event::ShellProperty { name, value } => self.shell_property(name, value),
            Event::Progress { state, progress } if progress.is_none_or(|value| value <= 100) => {
                self.progress(Some(ProgressSignal {
                    source: IntelligenceSource::Progress,
                    context_id: self.state.contexts.last().map(|context| context.id.clone()),
                    state,
                    progress,
                }))
            }
            Event::Progress { .. } => false,
            Event::ClearProgress => self.progress(None),
            Event::Title(bytes) => {
                set_text(&mut self.state.title, IntelligenceSource::Title, bytes)
            }
            Event::Cwd(bytes) => set_text(&mut self.state.cwd, IntelligenceSource::Cwd, bytes),
            Event::Bell => self.bell(),
            Event::Notification { title, body } => self.notification(title, body),
            Event::Context(body) => {
                body.len() <= 16 * 1024 && self.context(body, &mut context_exit_reported, now())
            }
            Event::Agent(body) => body.len() <= 16 * 1024 && self.agent(body),
            Event::Reset => self.reset(),
            Event::Acknowledge => self.acknowledge(),
            Event::Exited(code) => self.exited(code, now()),
        };
        let observed = self.observe_capability(event, changed);
        if changed || observed {
            self.state.revision = self.state.revision.saturating_add(1);
            if self.signals.capacity() != 0 || self.timeline.capacity() != 0 {
                let observation = super::history::SignalHistory::observation(
                    event,
                    &self.state,
                    context_exit_reported,
                );
                self.timeline
                    .observe(&observation, &self.state, &self.commands);
                self.signals.push_observation(observation);
            } else {
                // Disabled timelines still advance their cursor and report gaps.
                self.timeline.omit();
            }
        }
        changed || observed
    }

    fn observe_capability(&mut self, event: Event<'_>, changed: bool) -> bool {
        use super::CapabilityEvidence as Evidence;
        let capabilities = &mut self.state.capabilities;
        let slot = match event {
            Event::Shell {
                protocol: ShellProtocol::Osc133,
                ..
            } => &mut capabilities.osc133,
            Event::Shell {
                protocol: ShellProtocol::Osc633,
                ..
            } => &mut capabilities.osc633,
            Event::ShellProperty { .. } if changed => &mut capabilities.osc633,
            Event::Program { .. } | Event::ClearProgram(_) if changed => {
                &mut capabilities.program_status
            }
            Event::Progress { .. } | Event::ClearProgress if changed => &mut capabilities.progress,
            Event::Context(_) if changed => &mut capabilities.execution_context,
            Event::Agent(_) if changed => &mut capabilities.agent_metadata,
            _ => return false,
        };
        let observed = *slot != Evidence::Observed;
        *slot = Evidence::Observed;
        observed
    }

    fn shell_property(&mut self, name: &[u8], value: &[u8]) -> bool {
        let boolean = match name {
            b"Cwd" => None,
            b"IsWindows" | b"HasRichCommandDetection" => Some(match value {
                b"True" => true,
                b"False" => false,
                _ => return false,
            }),
            _ => return false,
        };
        let properties = self
            .state
            .shell_properties
            .get_or_insert_with(Default::default);
        if name == b"Cwd" {
            let text = display_text(value);
            let changed = properties.cwd.as_ref() != Some(&text);
            if changed {
                properties.cwd = Some(text);
            }
            return set_text(
                &mut self.state.cwd,
                IntelligenceSource::VsCodeShellIntegration,
                value,
            ) || changed;
        }
        let slot = if name == b"IsWindows" {
            &mut properties.is_windows
        } else {
            &mut properties.rich_command_detection
        };
        let changed = *slot != boolean;
        *slot = boolean;
        changed
    }

    /// Produce an owned snapshot, sorting programs by ID and resolving inherited names.
    /// Only sessions can supply replay status and a foreground process.
    pub fn snapshot(&self) -> TerminalIntelligence {
        let mut state = self.state.clone();
        for record in &mut state.programs {
            super::program::resolve_application(record, &self.state.programs);
        }
        state.programs.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        state
    }

    fn context(&mut self, payload: &[u8], exit_reported: &mut bool, at: Instant) -> bool {
        let state = &mut self.state;
        let update = context::update(&mut state.contexts, payload, &mut state.context_exit);
        *exit_reported = update.exit_reported;
        if !update.changed {
            return false;
        }
        if self
            .commands
            .sync_contexts(&state.contexts, state.revision.saturating_add(1), at)
        {
            // A nested shell's last prompt says nothing about its surviving parent.
            self.primary_prompt = None;
            state.shell = None;
            state.shell_properties = None;
        }
        self.progress_reports.retain(|progress| {
            progress
                .context_id
                .as_ref()
                .is_none_or(|id| state.contexts.iter().any(|context| context.id == *id))
        });
        state.progress = self.progress_reports.last().cloned();
        self.suspended_agents.retain(|agent| {
            agent
                .context_id
                .as_ref()
                .is_none_or(|id| state.contexts.iter().any(|context| context.id == *id))
        });
        if state.agent.as_ref().is_some_and(|agent| {
            agent
                .context_id
                .as_ref()
                .is_some_and(|id| !state.contexts.iter().any(|context| context.id == *id))
        }) {
            state.agent = None;
        }
        self.restore_parent_agent();
        self.prune_context_programs();
        true
    }

    fn agent(&mut self, payload: &[u8]) -> bool {
        let active = self.state.contexts.last().map(|context| &context.id);
        let revision = self.state.revision.saturating_add(1);
        let current = &mut self.state.agent;
        if current
            .as_ref()
            .is_some_and(|agent| agent.context_id.as_ref() != active)
        {
            // A child cannot patch the parent's report. Require a fresh identity.
            let mut fresh = None;
            if !agent::update(&mut fresh, payload, revision) {
                return false;
            }
            if let Some(parent) = current.take() {
                self.suspended_agents.push(parent);
            }
            *current = fresh;
        } else if !agent::update(current, payload, revision) {
            return false;
        }
        if let Some(agent) = current
            && agent.context_id.is_none()
        {
            agent.context_id = active.cloned();
        }
        self.restore_parent_agent();
        true
    }

    fn restore_parent_agent(&mut self) {
        if self.state.agent.is_none() {
            self.state.agent = self.suspended_agents.pop();
        }
    }

    fn clear_active_programs(&mut self) -> bool {
        self.retain_programs(|record| {
            matches!(record.state, ProgramState::Done | ProgramState::Error)
        })
    }

    fn shell(&mut self, next: ShellSignal, at: Instant) -> bool {
        self.commands.sync_contexts(
            &self.state.contexts,
            self.state.revision.saturating_add(1),
            at,
        );
        self.primary_prompt = match next.phase {
            ShellPhase::PromptStart
                if matches!(next.prompt_kind, None | Some(ShellPromptKind::Primary)) =>
            {
                Some(next.protocol)
            }
            ShellPhase::InputStart | ShellPhase::CommandLine => self
                .primary_prompt
                .filter(|protocol| *protocol == next.protocol),
            _ => None,
        };
        let repeated = self.state.shell.as_ref() == Some(&next);
        self.commands
            .shell(&next, repeated, self.state.revision.saturating_add(1), at);
        let boundary = next.phase == ShellPhase::CommandEnd
            || (next.phase == ShellPhase::PromptStart
                && matches!(next.prompt_kind, None | Some(ShellPromptKind::Primary)));
        let completed = next.phase == ShellPhase::CommandEnd;
        if completed {
            self.state.last_command = Some(CommandCompletion {
                revision: self.state.revision.saturating_add(1),
                exit_code: next.exit_code,
            });
        }
        // Every native boundary is an observation, including prompt redraws.
        self.state.shell = Some(next);
        if !boundary {
            return true;
        }
        self.clear_context_programs();
        // A nested shell's prompt or command end cannot retire its parent agent.
        let active = self.state.contexts.last().map(|context| &context.id);
        self.state
            .agent
            .take_if(|agent| agent.context_id.as_ref() == active);
        self.restore_parent_agent();
        true
    }

    fn progress(&mut self, next: Option<ProgressSignal>) -> bool {
        let active = self
            .state
            .contexts
            .last()
            .map(|context| context.id.as_str());
        let position = self
            .progress_reports
            .iter()
            .position(|progress| progress.context_id.as_deref() == active);
        match (position, next) {
            (Some(position), Some(progress)) => self.progress_reports[position] = progress,
            (Some(position), None) => {
                self.progress_reports.remove(position);
            }
            (None, Some(progress)) => self.progress_reports.push(progress),
            (None, None) => {}
        }
        self.state.progress = self.progress_reports.last().cloned();
        true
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
        self.primary_prompt = None;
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
        self.progress_reports.clear();
        self.state.progress = None;
        let agent = self.state.agent.take();
        self.suspended_agents.clear();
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
        self.primary_prompt = None;
        self.commands.reset();
        self.suspended_agents.clear();
        self.progress_reports.clear();
        self.state = TerminalIntelligence {
            revision: self.state.revision,
            capabilities: std::mem::take(&mut self.state.capabilities),
            process: self.state.process.take(),
            // UAPI contexts survive ordinary terminal resets, including RIS.
            contexts: std::mem::take(&mut self.state.contexts),
            context_exit: self.state.context_exit.take(),
            ..TerminalIntelligence::default()
        };
        true
    }
}
