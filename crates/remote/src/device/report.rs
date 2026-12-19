//! Owner-only coordination views. Presence and discovery never confer authority.
use super::{Control, DeviceClient, GuestGrant, Identity, runtime::Runtime};
use crate::{Active, EndpointAddr, EndpointId, Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Current inbound enrollment state, separate from an active terminal connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", content = "identity", rename_all = "snake_case")]
#[non_exhaustive]
pub enum EnrollmentState {
    Approved(Identity),
    Pending(Identity),
    Guest(GuestGrant),
    Expired(Identity),
    Revoked,
}

/// Complete local owner view. This is not proof of remote reachability or access.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceReport {
    pub device: EndpointId,
    pub enrollment: BTreeMap<EndpointId, EnrollmentState>,
    pub presence: Vec<Active>,
    pub discovered: Vec<EndpointAddr>,
}

impl DeviceReport {
    /// A comparison token for this complete view, not an authorization token.
    pub fn cursor(&self) -> [u8; 32] {
        let mut hash = blake3::Hasher::new_derive_key("terminal-engine device report v1");
        serde_json::to_writer(&mut hash, self).expect("serializing a device report");
        *hash.finalize().as_bytes()
    }

    fn expiry(&self) -> Option<u64> {
        self.enrollment
            .values()
            .filter_map(|state| match state {
                EnrollmentState::Approved(identity) | EnrollmentState::Pending(identity) => {
                    identity.grant.expires
                }
                EnrollmentState::Guest(guest) => guest.identity.grant.expires,
                _ => None,
            })
            .chain(self.presence.iter().filter_map(|active| active.expires))
            .min()
    }
}

impl DeviceClient {
    /// Read coordinated enrollment, revocation, presence and private discovery state.
    /// Only the owner key can use this operation.
    pub async fn device_report(&self) -> Result<DeviceReport> {
        self.request(Control::DeviceReport).await
    }

    /// Wait without polling. Changes between calls are detected by the cursor.
    /// Dropping the future cancels the wait and releases its broker capacity.
    pub async fn watch_device_report(&self, previous: &DeviceReport) -> Result<DeviceReport> {
        let report: DeviceReport = self
            .request(Control::WatchDeviceReport {
                since: previous.cursor(),
            })
            .await?;
        if report.device != previous.device {
            return Err(Error::Invalid(
                "device report belongs to another device".into(),
            ));
        }
        Ok(report)
    }
}

impl Runtime {
    pub(super) async fn device_report(&self, since: Option<[u8; 32]>) -> Result<DeviceReport> {
        // Register every source before the first read. Coalesced and lagged
        // notifications only cause another complete read, never partial replay.
        let mut updates = self.reports.subscribe();
        let mut presence = self.server.subscribe_active();
        let mut discovery = self.discovery.subscribe();
        loop {
            updates.borrow_and_update();
            presence.borrow_and_update();
            let report = {
                // Durable enrollment changes and their live grant effects share this lock.
                let _guard = self.updates.lock().await;
                let mut presence = self.server.active();
                presence.sort_unstable_by_key(|active| active.id);
                DeviceReport {
                    device: self.endpoint.id(),
                    enrollment: self.registry.enrollment()?,
                    presence,
                    discovered: self.discovery.discovered(),
                }
            };
            if since.is_none_or(|since| since != report.cursor()) {
                return Ok(report);
            }
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => return Err(Error::Denied),
                _ = crate::server::wait_expiry(report.expiry()) => {},
                result = updates.changed() => if result.is_err() { return Err(Error::Denied); },
                result = presence.changed() => if result.is_err() { return Err(Error::Denied); },
                result = discovery.recv() => if matches!(result, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    return Err(Error::Denied);
                },
            }
        }
    }
}
