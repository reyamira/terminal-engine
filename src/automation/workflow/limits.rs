use super::*;

/// Resource ceilings selected by a trusted host, not by an untrusted workflow.
/// Raising these limits does not grant session access or authorize input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkflowLimits {
    pub max_steps: usize,
    pub max_concurrency: usize,
    pub max_steps_per_poll: usize,
    pub max_input_bytes_per_poll: usize,
    pub max_output_bytes: usize,
    pub max_input_bytes: usize,
    pub max_dependencies_per_step: usize,
    pub max_subscription_matches: usize,
    pub max_condition_nodes: usize,
    pub max_condition_depth: usize,
    pub max_condition_bytes: usize,
    pub max_step_id_bytes: usize,
}

impl Default for WorkflowLimits {
    fn default() -> Self {
        Self {
            max_steps: MAX_STEPS,
            max_concurrency: MAX_STEPS,
            max_steps_per_poll: MAX_STEPS,
            max_input_bytes_per_poll: MAX_INPUT_BYTES,
            max_output_bytes: MAX_OUTPUT_BYTES,
            max_input_bytes: MAX_INPUT_BYTES,
            max_dependencies_per_step: MAX_STEPS,
            max_subscription_matches: MAX_STEPS,
            max_condition_nodes: MAX_STEPS,
            max_condition_depth: 32,
            max_condition_bytes: 4 * MAX_INPUT_BYTES,
            max_step_id_bytes: 128,
        }
    }
}

impl WorkflowLimits {
    /// Reject ceilings that cannot admit the required positive workflow budgets.
    /// Byte retention, total input, condition data, and dependency ceilings may be zero.
    pub fn validate(&self) -> Result<(), WorkflowError> {
        if self.max_steps == 0
            || self.max_concurrency == 0
            || self.max_steps_per_poll == 0
            || self.max_input_bytes_per_poll == 0
            || self.max_subscription_matches == 0
            || self.max_condition_nodes == 0
            || self.max_condition_depth == 0
            || self.max_step_id_bytes == 0
        {
            return Err(validation::invalid(
                None,
                "workflow host limits must be positive",
            ));
        }
        Ok(())
    }
}

/// The accepted host ceilings and execution budgets of one workflow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkflowEffectiveConfig {
    pub limits: WorkflowLimits,
    pub timeout: Duration,
    pub max_concurrency: usize,
    pub max_steps_per_poll: usize,
    pub max_input_bytes_per_poll: usize,
    pub max_output_bytes: usize,
}
