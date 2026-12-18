use crate::contract::Failure;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// Trusted host limits for a persistent Unix socket service.
/// These limits do not grant terminal permissions or change socket peer checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PersistentServiceConfig {
    /// Maximum simultaneous authenticated socket connections.
    pub max_clients: usize,
    /// Shared byte budget for queued and in-flight request frames.
    pub max_queued_bytes: usize,
    /// Maximum queued requests per connection, excluding its active request.
    pub max_queued_requests_per_client: usize,
    /// Deadline after the first request byte; idle connections have no deadline.
    pub request_timeout_ms: u64,
    /// Deadline for writing one response, including cancellation receipts.
    pub reply_timeout_ms: u64,
}

impl Default for PersistentServiceConfig {
    fn default() -> Self {
        Self {
            max_clients: 64,
            max_queued_bytes: 8 * 1024 * 1024,
            max_queued_requests_per_client: 16,
            request_timeout_ms: 60_000,
            reply_timeout_ms: 5_000,
        }
    }
}

impl PersistentServiceConfig {
    /// Validate before binding a socket or allocating connection admission.
    /// Capacity ceilings reflect Tokio representation limits, not deployment policy.
    pub fn validate(&self) -> Result<(), Failure> {
        for (name, capacity) in [
            ("max_clients", self.max_clients),
            ("max_queued_bytes", self.max_queued_bytes),
            (
                "max_queued_requests_per_client",
                self.max_queued_requests_per_client,
            ),
        ] {
            if capacity == 0 || capacity > Semaphore::MAX_PERMITS {
                return Err(Failure::new(
                    "invalid_policy",
                    format!("{name} must be between 1 and {}.", Semaphore::MAX_PERMITS),
                ));
            }
        }
        let now = Instant::now();
        for (name, milliseconds) in [
            ("request_timeout_ms", self.request_timeout_ms),
            ("reply_timeout_ms", self.reply_timeout_ms),
        ] {
            if milliseconds == 0
                || now
                    .checked_add(Duration::from_millis(milliseconds))
                    .is_none()
            {
                return Err(Failure::new(
                    "invalid_policy",
                    format!("{name} must be positive and representable as a deadline."),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn request_timeout(self) -> Duration {
        Duration::from_millis(self.request_timeout_ms)
    }

    pub(super) fn reply_timeout(self) -> Duration {
        Duration::from_millis(self.reply_timeout_ms)
    }
}
