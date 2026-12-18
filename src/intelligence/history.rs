//! Bounded structured observations. Command lines and error text never enter this history.
use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use super::{
    AgentMetadata, BlockedKind, ContextExit, Event, ExecutionContext, IntelligenceSource,
    ProgramState, ProgressSignal, ShellSignal, TerminalIntelligence,
};

/// Default retained signal-transition capacity.
pub const SIGNAL_HISTORY_LIMIT: usize = 256;

/// Evidence from accepted reports, not a claim that absent protocols are unsupported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CapabilityEvidence {
    #[default]
    Unknown,
    Observed,
}

/// Session-lifetime observations. Terminal resets do not erase protocol evidence.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SignalCapabilities {
    pub osc133: CapabilityEvidence,
    pub osc633: CapabilityEvidence,
    pub program_status: CapabilityEvidence,
    pub progress: CapabilityEvidence,
    pub execution_context: CapabilityEvidence,
    pub agent_metadata: CapabilityEvidence,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SignalTransition {
    pub revision: u64,
    pub source: IntelligenceSource,
    pub kind: SignalTransitionKind,
}

/// Structured state at the observation, even if a later event in the same write replaces it.
// Keep published Postcard identifiers stable, including the adjacent tag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case", tag = "type", content = "data")]
#[non_exhaustive]
pub enum SignalTransitionKind {
    Program {
        id: String,
        state: ProgramState,
        kind: Option<BlockedKind>,
        progress: Option<u8>,
        #[serde(default)]
        context_id: Option<String>,
    },
    ClearProgram {
        id: String,
    },
    Shell(ShellSignal),
    Progress(Option<ProgressSignal>),
    ShellProperty(super::ShellProperties),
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
    InteractiveApplication(super::InteractiveApplicationState),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SignalTransitionBatch {
    pub transitions: Vec<SignalTransition>,
    pub next_revision: u64,
    pub oldest_revision: u64,
    /// True when the caller's cursor precedes the retained window.
    pub gap: bool,
}

/// Allocation-free answer for a transition predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalMatch {
    pub matched: bool,
    pub gap: bool,
    pub oldest_revision: u64,
    pub next_revision: u64,
}

#[derive(Debug)]
pub(super) struct SignalHistory {
    entries: VecDeque<SignalTransition>,
    capacity: usize,
}

impl Default for SignalHistory {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            capacity: SIGNAL_HISTORY_LIMIT,
        }
    }
}

impl SignalHistory {
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        while self.entries.len() > capacity {
            self.entries.pop_front();
        }
        if capacity == 0 {
            self.entries = VecDeque::new();
        }
    }

    pub fn matches(
        &self,
        after: u64,
        revision: u64,
        mut predicate: impl FnMut(&SignalTransition) -> bool,
    ) -> SignalMatch {
        let oldest = self
            .entries
            .front()
            .map_or(revision.saturating_add(1), |item| item.revision);
        SignalMatch {
            matched: self
                .entries
                .iter()
                .filter(|item| item.revision > after)
                .any(&mut predicate),
            gap: after.saturating_add(1) < oldest,
            oldest_revision: oldest,
            next_revision: revision,
        }
    }

    pub fn after(&self, after: u64, revision: u64) -> SignalTransitionBatch {
        let oldest = self
            .entries
            .front()
            .map_or(revision.saturating_add(1), |item| item.revision);
        SignalTransitionBatch {
            transitions: self
                .entries
                .iter()
                .filter(|item| item.revision > after)
                .cloned()
                .collect(),
            next_revision: revision,
            oldest_revision: oldest,
            gap: after.saturating_add(1) < oldest,
        }
    }

    pub fn observation(
        event: Event<'_>,
        state: &TerminalIntelligence,
        context_exit_reported: bool,
    ) -> SignalTransition {
        use SignalTransitionKind as Kind;
        let kind = match event {
            Event::Program {
                id,
                state: program_state,
                kind,
                progress,
                ..
            } => Kind::Program {
                id: String::from_utf8_lossy(id).into_owned(),
                state: program_state,
                kind,
                progress,
                context_id: state.contexts.last().map(|context| context.id.clone()),
            },
            Event::ClearProgram(id) => Kind::ClearProgram {
                id: String::from_utf8_lossy(id).into_owned(),
            },
            Event::Shell { .. } => Kind::Shell(state.shell.clone().expect("applied shell signal")),
            Event::ShellProperty { .. } => Kind::ShellProperty(
                state
                    .shell_properties
                    .clone()
                    .expect("applied shell property"),
            ),
            Event::Progress { .. } => Kind::Progress(state.progress.clone()),
            Event::ClearProgress => Kind::Progress(None),
            Event::Context(_) => Kind::Context {
                contexts: state.contexts.clone(),
                exit: if context_exit_reported {
                    state.context_exit.clone()
                } else {
                    None
                },
            },
            Event::Agent(_) => Kind::Agent(state.agent.clone()),
            Event::Reset => Kind::Reset,
            Event::Acknowledge => Kind::Acknowledge,
            Event::Exited(code) => Kind::Exited(code),
            Event::Title(_) => Kind::Title,
            Event::Cwd(_) => Kind::Cwd,
            Event::Bell => Kind::Bell,
            Event::Notification { .. } => Kind::Notification,
        };
        SignalTransition {
            revision: state.revision,
            source: event.source(),
            kind,
        }
    }

    pub(super) fn push_observation(&mut self, observation: SignalTransition) {
        if self.capacity == 0 {
            return;
        }
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(observation);
    }
}
