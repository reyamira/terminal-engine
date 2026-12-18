//! Independent trusted-host policies and their effective operation report.

use crate::{contract::Failure, document, launch::LaunchPolicy, workflow};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::num::NonZeroUsize;
pub use terminal_engine::automation::owner::OwnerConfig as OwnerPolicy;

/// Composition of independently configurable operation policy families.
/// Client requests cannot change these host-owned ceilings or grants.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct OperationPolicies {
    pub launch: LaunchPolicy,
    pub pending_limit: NonZeroUsize,
    pub document: document::Policy,
    pub workflow: workflow::Policy,
}

impl Default for OperationPolicies {
    fn default() -> Self {
        Self {
            launch: LaunchPolicy::default(),
            pending_limit: crate::host::DEFAULT_PENDING_LIMIT,
            document: document::Policy::default(),
            workflow: workflow::Policy::default(),
        }
    }
}

impl OperationPolicies {
    pub fn validate(&self) -> Result<(), Failure> {
        self.launch.validate()?;
        self.document.validate()?;
        self.workflow.validate()?;
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SessionConfiguration {
    pub session_id: String,
    pub terminal: terminal_engine::TerminalPolicy,
    pub intelligence_retention: terminal_engine::IntelligenceRetention,
    pub document: Option<DocumentConfiguration>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DocumentConfiguration {
    pub capturing: bool,
    pub max_commands: usize,
    pub max_bytes: usize,
    pub max_output_bytes: usize,
    pub capture_screens: bool,
}

/// Owner is absent when operations use an embedding host's scheduler.
/// Session is absent unless the request explicitly selects a session.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EffectiveConfig {
    pub operations: OperationPolicies,
    pub owner: Option<OwnerPolicy>,
    pub session: Option<SessionConfiguration>,
}
