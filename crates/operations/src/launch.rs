//! Trusted-host defaults for newly spawned operation sessions.

use crate::contract::Failure;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use terminal_engine::{IntelligenceRetention, SemanticCapture, SessionOptions, TerminalPolicy};

/// Resource tuning never grants capture consent or operation authority.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LaunchPolicy {
    pub terminal: TerminalPolicy,
    pub intelligence_retention: IntelligenceRetention,
    /// Explicit host consent to retain child command and error payloads.
    pub full_capture_consent: bool,
}

impl LaunchPolicy {
    pub fn validate(&self) -> Result<(), Failure> {
        if self.terminal.semantic_capture == SemanticCapture::Full && !self.full_capture_consent {
            return Err(Failure::new(
                "consent_required",
                "Full semantic capture requires explicit host capture consent.",
            ));
        }
        Ok(())
    }

    pub fn apply(&self, options: SessionOptions) -> Result<SessionOptions, Failure> {
        self.validate()?;
        let mut options = options.with_terminal_policy(self.terminal);
        options.intelligence_retention = self.intelligence_retention;
        Ok(options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_capture_requires_consent_independent_of_retention() {
        let mut policy = LaunchPolicy::default();
        policy.terminal.semantic_capture = SemanticCapture::Full;
        policy.intelligence_retention.command_capacity = 0;
        assert_eq!(policy.validate().unwrap_err().code, "consent_required");
        policy.full_capture_consent = true;
        let options = policy.apply(SessionOptions::default()).unwrap();
        assert_eq!(options.semantic_capture, SemanticCapture::Full);
        assert_eq!(options.intelligence_retention.command_capacity, 0);
    }

    #[test]
    fn disabled_capture_and_replies_remain_independent() {
        let mut policy = LaunchPolicy::default();
        policy.terminal.semantic_capture = SemanticCapture::Disabled;
        policy.terminal.reply_policy = terminal_engine::ReplyPolicy::HostManaged;
        policy.terminal.clipboard.write_max_bytes = 1;
        let options = policy.apply(SessionOptions::default()).unwrap();
        assert_eq!(options.semantic_capture, SemanticCapture::Disabled);
        assert_eq!(
            options.reply_policy,
            terminal_engine::ReplyPolicy::HostManaged
        );
        assert!(!options.clipboard_write);
        assert_eq!(options.clipboard_write_max_bytes, 1);
    }
}
