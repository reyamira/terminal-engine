//! Bounded dependency graphs over sessions on one scheduler owner thread.
//!
//! Steps execute once. Conditions use the existing native and explicit-report
//! predicates. No scheduler borrow survives a poll, and no worker threads start.

mod limits;
mod runtime;
#[cfg(test)]
mod tests;
mod validation;

pub use limits::{WorkflowEffectiveConfig, WorkflowLimits};

use super::{Cancel, Condition, RevisionGuard};
use crate::{InputReceipt, Scheduler, SessionId, SessionUpdate};
use serde::{Deserialize, Serialize};
use std::{fmt, time::Duration};
use web_time::Instant;

/// Default host ceiling. Trusted hosts can override it with [`WorkflowLimits`].
pub const MAX_STEPS: usize = 1024;
/// Default host ceiling. Trusted hosts can override it with [`WorkflowLimits`].
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
/// Default host ceiling. Trusted hosts can override it with [`WorkflowLimits`].
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_CONCURRENCY: usize = 16;
pub const DEFAULT_MAX_STEPS_PER_POLL: usize = 64;
pub const DEFAULT_MAX_INPUT_BYTES_PER_POLL: usize = 64 * 1024;

/// A finite DAG. Every step, dependency, condition and input is checked before execution.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkflowSpec {
    pub steps: Vec<WorkflowStep>,
    pub timeout: Duration,
    pub max_concurrency: usize,
    pub max_steps_per_poll: usize,
    pub max_input_bytes_per_poll: usize,
    /// Aggregate retained visible text, including active subscription evidence.
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: usize,
}

impl Default for WorkflowSpec {
    fn default() -> Self {
        Self {
            steps: Vec::new(),
            timeout: Duration::from_secs(30),
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
            max_steps_per_poll: DEFAULT_MAX_STEPS_PER_POLL,
            max_input_bytes_per_poll: DEFAULT_MAX_INPUT_BYTES_PER_POLL,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

fn default_max_output_bytes() -> usize {
    DEFAULT_MAX_OUTPUT_BYTES
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkflowStep {
    pub id: String,
    pub session: SessionId,
    /// All dependencies must succeed. Failed or skipped dependencies skip this step.
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// An implicit dependency on a branch, with its required result.
    #[serde(default)]
    pub when: Option<BranchDependency>,
    pub action: WorkflowAction,
}

impl WorkflowStep {
    pub fn new(id: impl Into<String>, session: SessionId, action: WorkflowAction) -> Self {
        Self {
            id: id.into(),
            session,
            dependencies: Vec::new(),
            when: None,
            action,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BranchDependency {
    pub step: String,
    pub matched: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum WorkflowAction {
    #[non_exhaustive]
    Wait {
        condition: Condition,
    },
    /// Count distinct subscription deliveries, retaining only the last observation.
    /// A delivery can cover several retained transitions; this is not a journal drain.
    #[non_exhaustive]
    Subscribe {
        condition: Condition,
        matches: usize,
    },
    /// Test once when dependencies complete. A pending or unknown condition is false.
    #[non_exhaustive]
    Branch {
        condition: Condition,
    },
    /// Submit literal bytes once, atomically within the poll byte budget.
    /// A guard detects stale state; it does not authorize input.
    #[non_exhaustive]
    Input {
        bytes: Vec<u8>,
        guard: RevisionGuard,
    },
    /// Use a successful same-session observation as the input revision guard.
    /// This observation step is also an implicit dependency.
    #[non_exhaustive]
    InputFrom {
        bytes: Vec<u8>,
        step: String,
    },
    Capture,
}

impl WorkflowAction {
    pub fn wait(condition: Condition) -> Self {
        Self::Wait { condition }
    }

    pub fn subscribe(condition: Condition, matches: usize) -> Self {
        Self::Subscribe { condition, matches }
    }

    pub fn branch(condition: Condition) -> Self {
        Self::Branch { condition }
    }

    pub fn input(bytes: Vec<u8>, guard: RevisionGuard) -> Self {
        Self::Input { bytes, guard }
    }

    pub fn input_from(bytes: Vec<u8>, step: impl Into<String>) -> Self {
        Self::InputFrom {
            bytes,
            step: step.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkflowStatus {
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkflowStepStatus {
    Pending,
    Running,
    Succeeded,
    Skipped,
    Failed,
    Cancelled,
    TimedOut,
}

/// Serializable evidence from applied state. Text remains untrusted data.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct WorkflowObservation {
    pub revisions: RevisionGuard,
    pub visible_text: String,
    pub output_drained: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkflowValue {
    #[non_exhaustive]
    Observation { observation: WorkflowObservation },
    #[non_exhaustive]
    Subscription {
        matches: usize,
        observation: WorkflowObservation,
    },
    #[non_exhaustive]
    Branch { matched: bool },
    #[non_exhaustive]
    Input {
        bytes: usize,
        receipt: Option<InputReceipt>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct WorkflowStepResult {
    pub id: String,
    pub session: SessionId,
    pub status: WorkflowStepStatus,
    /// Time since this step became runnable, excluding dependency waits.
    pub elapsed: Duration,
    /// Partial subscription evidence is retained on cancellation and failure.
    pub result: Option<WorkflowValue>,
    pub diagnostic: Option<WorkflowError>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct WorkflowOutput {
    pub status: WorkflowStatus,
    /// Results retain specification order, not completion order.
    pub steps: Vec<WorkflowStepResult>,
    pub elapsed: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkflowErrorCode {
    InvalidSpec,
    MissingSession,
    Cancelled,
    TimedOut,
    AlreadyCompleted,
    DeadlineOverflow,
    Session,
    StaleRevision,
    SignalGap,
    EventGap,
    Driver,
    DependencyFailed,
    BranchNotSelected,
    OutputLimit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkflowError {
    pub code: WorkflowErrorCode,
    pub message: String,
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<WorkflowErrorDetails>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkflowErrorDetails {
    MissingSession {
        session: SessionId,
    },
    StaleRevision {
        expected: RevisionGuard,
        actual: RevisionGuard,
    },
    SignalGap {
        after_revision: u64,
        oldest_revision: u64,
    },
    EventGap {
        cursor: u64,
        oldest_sequence: u64,
    },
    Dependency {
        step: String,
    },
    OutputLimit {
        limit_bytes: usize,
        retained_bytes: usize,
        observation_bytes: usize,
    },
}

impl fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(step) = &self.step {
            write!(f, "step {step}: ")?;
        }
        f.write_str(&self.message)
    }
}
impl std::error::Error for WorkflowError {}

#[derive(Debug)]
pub enum WorkflowPoll {
    /// Wake on a scheduler notification or this deadline. A past deadline is a budget yield.
    Pending {
        deadline: Instant,
    },
    Completed(WorkflowOutput),
}

/// One owner-thread workflow with one absolute deadline and cancellation handle.
/// Completed workflows cannot run again. Runtime failures are structured results.
pub struct Workflow {
    steps: Vec<runtime::Step>,
    started: Instant,
    deadline: Instant,
    cancel: Cancel,
    output_budget: runtime::OutputBudget,
    cursor: usize,
    completed: bool,
    effective_config: WorkflowEffectiveConfig,
}

impl Workflow {
    /// Service output first. This method neither services nor waits.
    pub fn poll(&mut self, scheduler: &mut Scheduler) -> Result<WorkflowPoll, WorkflowError> {
        self.poll_updates(scheduler, &[])
    }

    /// Every service batch reaches `drive`, including unrelated sessions and errors.
    /// The callback must not block. Use `poll_updates` in an existing owner loop.
    pub fn run(
        &mut self,
        scheduler: &mut Scheduler,
        mut drive: impl FnMut(&mut Scheduler, &[SessionUpdate]) -> crate::Result<()>,
    ) -> Result<WorkflowOutput, WorkflowError> {
        loop {
            if self.completed {
                return Err(runtime::completed_error());
            }
            if self.cancel.is_cancelled() || Instant::now() >= self.deadline {
                if let WorkflowPoll::Completed(output) = self.poll(scheduler)? {
                    return Ok(output);
                }
            }
            let updates = scheduler.service();
            if let Err(error) = drive(scheduler, &updates) {
                return Ok(self.finish_all(
                    WorkflowStatus::Failed,
                    WorkflowError {
                        code: WorkflowErrorCode::Driver,
                        message: error.to_string(),
                        step: None,
                        details: None,
                    },
                ));
            }
            match self.poll_updates(scheduler, &updates)? {
                WorkflowPoll::Completed(output) => return Ok(output),
                WorkflowPoll::Pending { deadline } => {
                    scheduler.wait_until(Some(deadline));
                }
            }
        }
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }
    /// Report the validated host ceilings and accepted execution budgets.
    pub fn effective_config(&self) -> &WorkflowEffectiveConfig {
        &self.effective_config
    }
    pub fn cancellation_handle(&self) -> Cancel {
        self.cancel.clone()
    }
}
