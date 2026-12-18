//! Host-selected retention budgets, independent of capture consent and permissions.
use serde::{Deserialize, Serialize};

/// Entry capacities for local structured history. Storage grows only as reports arrive.
/// Zero disables a history. Active command records remain until their scope closes,
/// even when they exceed `command_capacity`; shell scope depth bounds this evidence.
/// Increasing a capacity cannot recover evicted or omitted observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct IntelligenceRetention {
    pub command_capacity: usize,
    pub prompt_capacity: usize,
    pub signal_capacity: usize,
    pub timeline_capacity: usize,
}

impl Default for IntelligenceRetention {
    fn default() -> Self {
        Self {
            command_capacity: super::COMMAND_HISTORY_LIMIT,
            prompt_capacity: super::PROMPT_HISTORY_LIMIT,
            signal_capacity: super::SIGNAL_HISTORY_LIMIT,
            timeline_capacity: 0,
        }
    }
}
