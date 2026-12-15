//! Read-only capture requests and portable native-state evidence.
//!
//! Monotonic `Instant` values stay in the engine. Synchronization evidence keeps
//! the native active flag and epoch; release reports the separate capture fail-safe.
//! This operation never submits input or changes the application's native hold.

use crate::contract::{Condition, Snapshot, latest, timeout};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use terminal_engine::automation;

fn synchronization_timeout() -> u64 {
    1_000
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CaptureRequest {
    #[serde(default = "latest")]
    pub session_id: String,
    pub condition: Condition,
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
    /// Separate native-hold release fail-safe; never extends the total timeout.
    #[serde(default = "synchronization_timeout")]
    pub synchronization_timeout_ms: u64,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Captured {
    pub status: CaptureStatus,
    pub snapshot: Snapshot,
    pub evidence: CaptureEvidence,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureStatus {
    Matched,
    TimedOut,
    Cancelled,
    InputClosed,
}

impl From<automation::CaptureStatus> for CaptureStatus {
    fn from(status: automation::CaptureStatus) -> Self {
        match status {
            automation::CaptureStatus::Matched => Self::Matched,
            automation::CaptureStatus::TimedOut => Self::TimedOut,
            automation::CaptureStatus::Cancelled => Self::Cancelled,
            automation::CaptureStatus::InputClosed => Self::InputClosed,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CaptureEvidence {
    pub revisions: automation::RevisionGuard,
    /// None means the condition was not evaluated for the captured revision.
    pub condition_matched: Option<bool>,
    /// Covers output already received at capture creation, not future output.
    pub output_barrier_reached: bool,
    /// Read-only capture submits no input and therefore has no delivery receipt.
    pub input_delivery: Option<InputDelivery>,
    pub synchronization: SynchronizationState,
    pub release: SynchronizationRelease,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputDelivery {
    pub accepted_bytes: u64,
    /// OS delivery does not prove that the child processed these bytes.
    pub delivered_bytes: u64,
    pub state: InputDeliveryState,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputDeliveryState {
    Pending,
    Delivered,
    Closed,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SynchronizationState {
    pub active: bool,
    pub epoch: u64,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SynchronizationRelease {
    NotHeld,
    Released,
    Pending,
    /// The capture fail-safe elapsed; the native hold can still be active.
    TimedOut,
}

impl From<automation::CaptureEvidence> for CaptureEvidence {
    fn from(evidence: automation::CaptureEvidence) -> Self {
        Self {
            revisions: evidence.revisions,
            condition_matched: evidence.condition_matched,
            output_barrier_reached: evidence.output_barrier_reached,
            input_delivery: evidence.input_delivery.map(|delivery| InputDelivery {
                accepted_bytes: delivery.accepted_bytes,
                delivered_bytes: delivery.delivered_bytes,
                state: match delivery.state {
                    terminal_engine::InputDeliveryState::Pending => InputDeliveryState::Pending,
                    terminal_engine::InputDeliveryState::Delivered => InputDeliveryState::Delivered,
                    terminal_engine::InputDeliveryState::Closed => InputDeliveryState::Closed,
                },
            }),
            synchronization: SynchronizationState {
                active: evidence.synchronization.active,
                epoch: evidence.synchronization.epoch,
            },
            release: match evidence.release {
                automation::SynchronizationRelease::NotHeld => SynchronizationRelease::NotHeld,
                automation::SynchronizationRelease::Released => SynchronizationRelease::Released,
                automation::SynchronizationRelease::Pending => SynchronizationRelease::Pending,
                automation::SynchronizationRelease::TimedOut => SynchronizationRelease::TimedOut,
            },
        }
    }
}
