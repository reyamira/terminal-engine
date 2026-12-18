//! Owner-thread inspection and keyboard admission for generated bindings.
use crate::{InputReceipt, KeyInput, Result, RevisionGuard, Session, owner};
use std::sync::Arc;

#[uniffi::export]
impl Session {
    /// Encode one key with live terminal modes and return admission evidence.
    /// Empty encodings have zero-byte receipts. Delivery never proves child processing.
    pub fn key(&self, event: KeyInput, guard: Option<RevisionGuard>) -> Result<Arc<InputReceipt>> {
        let event = event.native().map_err(super::local::invalid)?;
        self.request(|reply| owner::Request::Key(event, guard, reply))
    }

    /// Read native viewport, screen, or history text in a supported native format.
    /// This is sensitive terminal content, unlike diagnostics_json().
    pub fn read(&self, scope: String, format: String) -> Result<String> {
        let scope = scope.parse().map_err(crate::engine)?;
        let format = format.parse().map_err(crate::engine)?;
        self.request(|reply| owner::Request::Read(scope, format, reply))
    }

    /// Privacy-safe counters and evidence, never terminal text, paths, keys, or process names.
    /// Native state is sampled on the owner; mailbox counters are concurrent estimates.
    /// The snapshot describes this local session, not command success or child processing.
    pub fn diagnostics_json(&self) -> Result<String> {
        let mut value = self.request(owner::Request::Diagnostics)?;
        let mailbox = self.owner.statistics();
        value["mailbox"] = serde_json::json!({
            "capacity": mailbox.capacity,
            "queued_requests": mailbox.queued_requests,
            "admitted": mailbox.admitted,
            "dispatched": mailbox.dispatched,
            "rejected_full": mailbox.rejected_full,
            "rejected_stopped": mailbox.rejected_stopped,
            "running": mailbox.running,
        });
        serde_json::to_string(&value).map_err(crate::internal)
    }

    /// Opt in to bounded future semantic evidence. Zero clears and disables retention.
    /// Returns the native effective capacity. No historical terminal data is backfilled.
    pub fn set_semantic_timeline_capacity(&self, capacity: u32) -> Result<u32> {
        self.request(|reply| owner::Request::TimelineCapacity(capacity, reply))
    }

    /// Canonical native timeline JSON after a revision, including retention gaps.
    /// Entries can contain child-reported context and metadata. Treat them as sensitive data.
    /// This local opt-in does not grant remote clients access to the timeline.
    pub fn semantic_timeline_json(&self, after_revision: u64) -> Result<String> {
        self.request(|reply| owner::Request::Timeline(after_revision, reply))
    }
}
