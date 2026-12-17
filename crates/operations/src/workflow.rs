//! Bounded workflow requests executed on the operation host's scheduler.

use crate::contract::Failure;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{sync::LazyLock, time::Duration};
use terminal_engine::automation::workflow::{self, WorkflowError, WorkflowErrorCode, WorkflowSpec};
pub use terminal_engine::automation::workflow::{WorkflowAction, WorkflowOutput, WorkflowStep};

fn concurrency() -> usize {
    workflow::DEFAULT_MAX_CONCURRENCY
}
fn poll_steps() -> usize {
    workflow::DEFAULT_MAX_STEPS_PER_POLL
}
fn poll_bytes() -> usize {
    workflow::DEFAULT_MAX_INPUT_BYTES_PER_POLL
}
fn output_bytes() -> usize {
    workflow::DEFAULT_MAX_OUTPUT_BYTES
}

/// A workflow uses explicit session UUIDs, including on CLI and MCP surfaces.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    #[schemars(length(min = 1, max = workflow::MAX_STEPS))]
    pub steps: Vec<WorkflowStep>,
    /// One total deadline, from 1 millisecond through 24 hours.
    #[serde(default = "crate::contract::timeout")]
    #[schemars(range(min = 1, max = 86400000))]
    pub timeout_ms: u64,
    #[serde(default = "concurrency")]
    #[schemars(range(min = 1, max = workflow::MAX_STEPS))]
    pub max_concurrency: usize,
    #[serde(default = "poll_steps")]
    #[schemars(range(min = 1, max = workflow::MAX_STEPS))]
    pub max_steps_per_poll: usize,
    #[serde(default = "poll_bytes")]
    #[schemars(range(min = 1, max = workflow::MAX_INPUT_BYTES))]
    pub max_input_bytes_per_poll: usize,
    /// Aggregate UTF-8 bytes retained across workflow observations.
    #[serde(default = "output_bytes")]
    #[schemars(range(min = 0, max = workflow::MAX_OUTPUT_BYTES))]
    pub max_output_bytes: usize,
}

impl Request {
    pub(crate) fn has_input(&self) -> bool {
        self.steps.iter().any(|step| match &step.action {
            WorkflowAction::Input { .. } | WorkflowAction::InputFrom { .. } => true,
            WorkflowAction::Wait { .. }
            | WorkflowAction::Subscribe { .. }
            | WorkflowAction::Branch { .. }
            | WorkflowAction::Capture => false,
        })
    }

    pub(crate) fn into_spec(self) -> Result<WorkflowSpec, Failure> {
        if !(1..=86_400_000).contains(&self.timeout_ms) {
            return Err(Failure::new(
                "invalid_workflow",
                "Workflow timeout_ms must be from 1 through 86400000.",
            ));
        }
        Ok(WorkflowSpec {
            steps: self.steps,
            timeout: Duration::from_millis(self.timeout_ms),
            max_concurrency: self.max_concurrency,
            max_steps_per_poll: self.max_steps_per_poll,
            max_input_bytes_per_poll: self.max_input_bytes_per_poll,
            max_output_bytes: self.max_output_bytes,
        })
    }
}

/// Validate the existing JSON tree against the trusted successful wire schema.
pub(crate) fn checked_output(value: serde_json::Value) -> Result<serde_json::Value, Failure> {
    static VALIDATOR: LazyLock<Result<opcon::SchemaValidator, opcon::ContractError>> =
        LazyLock::new(|| opcon::SchemaValidator::new(&opcon::output_schema::<WorkflowOutput>()));
    let validator = VALIDATOR.as_ref().map_err(Clone::clone)?;
    if !validator.is_valid(&value) {
        return Err(opcon::ContractError::invalid_response().into());
    }
    Ok(value)
}

pub(crate) fn error(error: WorkflowError) -> Failure {
    let code = match error.code {
        WorkflowErrorCode::InvalidSpec => "invalid_workflow",
        WorkflowErrorCode::MissingSession => "missing_session",
        WorkflowErrorCode::Cancelled => "cancelled",
        WorkflowErrorCode::TimedOut => "timeout",
        WorkflowErrorCode::AlreadyCompleted => "already_completed",
        WorkflowErrorCode::DeadlineOverflow => "invalid_timeout",
        WorkflowErrorCode::Session => "session_error",
        WorkflowErrorCode::StaleRevision => "stale_revision",
        WorkflowErrorCode::SignalGap => "signal_gap",
        WorkflowErrorCode::EventGap => "event_gap",
        WorkflowErrorCode::Driver => "driver_error",
        WorkflowErrorCode::OutputLimit => "output_limit",
        WorkflowErrorCode::DependencyFailed => "dependency_failed",
        WorkflowErrorCode::BranchNotSelected => "branch_not_selected",
    };
    Failure::new(code, error)
}

#[cfg(test)]
mod tests {
    use super::checked_output;
    use serde_json::json;

    #[test]
    fn checked_output_rejects_malformed_workflow_evidence() {
        let valid = json!({
            "status":"succeeded",
            "elapsed":{"secs":0,"nanos":0},
            "steps":[{
                "id":"branch",
                "session":"00000000-0000-0000-0000-000000000000",
                "status":"succeeded",
                "elapsed":{"secs":0,"nanos":0},
                "result":{"type":"branch","matched":true},
                "diagnostic":null
            }]
        });
        assert_eq!(checked_output(valid.clone()).unwrap(), valid);
        for (pointer, replacement) in [
            ("/steps/0/status", json!("invented")),
            ("/steps/0/result/matched", json!("private output")),
            ("/elapsed/secs", json!(-1)),
        ] {
            let mut value = valid.clone();
            *value.pointer_mut(pointer).unwrap() = replacement;
            let error = checked_output(value).unwrap_err();
            assert_eq!(error.code, "invalid_response");
            assert!(!error.message.contains("private output"));
        }
    }
}
