//! Bounded workflow requests executed on the operation host's scheduler.

use crate::contract::Failure;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use terminal_engine::automation::workflow::{self, WorkflowSpec};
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

/// Trusted host workflow ceilings. Requests cannot replace this policy.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub limits: workflow::WorkflowLimits,
    pub max_timeout_ms: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            limits: workflow::WorkflowLimits::default(),
            max_timeout_ms: 86_400_000,
        }
    }
}

impl Policy {
    pub fn validate(&self) -> Result<(), Failure> {
        self.limits.validate().map_err(Failure::from)?;
        if self.max_timeout_ms == 0 {
            return Err(Failure::new(
                "invalid_workflow",
                "Workflow host timeout limit must be positive.",
            ));
        }
        Ok(())
    }
}

/// A workflow uses explicit session UUIDs, including on CLI and MCP surfaces.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    #[schemars(length(min = 1))]
    pub steps: Vec<WorkflowStep>,
    /// One total deadline, in positive milliseconds.
    #[serde(default = "crate::contract::timeout")]
    #[schemars(range(min = 1))]
    pub timeout_ms: u64,
    #[serde(default = "concurrency")]
    #[schemars(range(min = 1))]
    pub max_concurrency: usize,
    #[serde(default = "poll_steps")]
    #[schemars(range(min = 1))]
    pub max_steps_per_poll: usize,
    #[serde(default = "poll_bytes")]
    #[schemars(range(min = 1))]
    pub max_input_bytes_per_poll: usize,
    /// Aggregate UTF-8 bytes retained across workflow observations.
    #[serde(default = "output_bytes")]
    #[schemars(range(min = 0))]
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
            // Future actions must not bypass the host's input permission.
            _ => true,
        })
    }

    pub(crate) fn into_spec_with_policy(self, policy: &Policy) -> Result<WorkflowSpec, Failure> {
        policy.validate()?;
        if !(1..=policy.max_timeout_ms).contains(&self.timeout_ms) {
            return Err(Failure::new(
                "invalid_workflow",
                "Workflow timeout_ms must be positive and within the host limit.",
            ));
        }
        let mut spec = WorkflowSpec::default();
        spec.steps = self.steps;
        spec.timeout = Duration::from_millis(self.timeout_ms);
        spec.max_concurrency = self.max_concurrency;
        spec.max_steps_per_poll = self.max_steps_per_poll;
        spec.max_input_bytes_per_poll = self.max_input_bytes_per_poll;
        spec.max_output_bytes = self.max_output_bytes;
        Ok(spec)
    }
}

#[cfg(test)]
mod tests {
    use crate::contract::{Failure, TerminalContract};
    use serde_json::json;

    #[test]
    fn host_policy_controls_workflow_limits_and_timeout_without_request_escalation() {
        let request = || {
            serde_json::from_value::<super::Request>(json!({
                "steps": [{
                    "id": "capture",
                    "session": "00000000-0000-0000-0000-000000000000",
                    "action": {"type": "capture"}
                }],
                "timeout_ms": 86400001,
                "max_concurrency": 1025,
                "max_output_bytes": 16777217
            }))
            .unwrap()
        };
        let mut policy = super::Policy::default();
        assert!(request().into_spec_with_policy(&policy).is_err());
        policy.max_timeout_ms = 86_400_001;
        assert!(
            request()
                .into_spec_with_policy(&policy)
                .unwrap()
                .validate_with_limits(&policy.limits)
                .is_err()
        );
        policy.limits.max_concurrency = 1025;
        policy.limits.max_output_bytes = 16 * 1024 * 1024 + 1;
        let spec = request().into_spec_with_policy(&policy).unwrap();
        spec.validate_with_limits(&policy.limits).unwrap();
        assert_eq!(spec.timeout, std::time::Duration::from_millis(86_400_001));
        assert_eq!(spec.max_concurrency, 1025);
        assert_eq!(spec.max_output_bytes, 16 * 1024 * 1024 + 1);
        policy.max_timeout_ms = 0;
        assert!(request().into_spec_with_policy(&policy).is_err());
        assert!(
            serde_json::from_value::<super::Request>(json!({
                "steps": [],
                "limits": {"max_steps": 2048}
            }))
            .is_err()
        );
    }

    #[test]
    fn registry_rejects_malformed_workflow_evidence() {
        let registry = TerminalContract::try_registry().unwrap();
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
        assert_eq!(registry.validate_output("workflow", &valid), Ok(()));
        for (pointer, replacement) in [
            ("/steps/0/status", json!("invented")),
            ("/steps/0/result/matched", json!("private output")),
            ("/elapsed/secs", json!(-1)),
        ] {
            let mut value = valid.clone();
            *value.pointer_mut(pointer).unwrap() = replacement;
            let error = Failure::from(registry.validate_output("workflow", &value).unwrap_err());
            assert_eq!(error.code, "invalid_response");
            assert!(!error.message.contains("private output"));
        }
    }
}
