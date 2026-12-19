//! Optional device service. A device credential never crosses the application API.
//! The host checks device grants. The local broker separately checks application grants.
//!
//! To host sessions from several local processes, give each publisher its own
//! application key and the public [`Device::local_addr`]. Approve its public ID
//! with [`Control::SetPublisher`] or `grant publisher ID` in the owner panel.
//! This dedicated key cannot also act as a device or a broker client.
//!
//! Each app selects existing sessions with [`DeviceClient::publish`] and retains
//! its [`Publication`]. The daemon routes terminal requests back over the same
//! authenticated loopback connection. It never dials an app-supplied target.
//! A publisher without history permission offers visible text only. Remote
//! peers still need their own device grant and must claim the session to write.
//! Use [`Control::RevokeApp`] to withdraw a publisher and revoke its key.
pub mod broker;
mod client;
#[cfg(feature = "directory")]
pub use client::DirectoryUpdate;
mod guest;
pub use guest::Guest;
#[cfg(feature = "directory")]
mod directory;
#[cfg(feature = "directory")]
pub use directory::DirectoryEntry;
pub mod discovery;
pub mod managed;
pub mod panel;
pub(crate) mod provider;
pub use provider::Publication;
pub mod registry;
#[cfg(feature = "relay-server")]
pub mod relay;
mod report;
pub use report::{DeviceReport, EnrollmentState};
mod rpc;
mod runtime;
mod service;
#[cfg(feature = "tailnet")]
pub mod tailnet;

use crate::{Access, EndpointAddr, EndpointId, Request, SessionId, Uuid};
pub use rpc::{DeviceClient, control};
pub(crate) use rpc::{preflight_input, provider_images};
use serde::{Deserialize, Serialize};
pub use service::{AdmissionLimits, Config, Device, FileRoot, StateLock, lock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PAIR_ALPN: &[u8] = b"terminal-engine/pair/1";

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before Unix epoch")
        .as_secs()
}

/// An omitted session permits all hosted sessions. Expiry is exclusive, in Unix seconds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    #[serde(default)]
    pub access: Access,
    #[serde(default)]
    pub session: Option<SessionId>,
    #[serde(default)]
    pub expires: Option<u64>,
}
impl Grant {
    pub fn valid(&self) -> bool {
        self.expires.is_none_or(|end| end > now())
    }
    pub fn allows(&self, id: SessionId) -> bool {
        self.valid() && self.session.is_none_or(|only| only == id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub name: String,
    pub grant: Grant,
}

/// Temporary authority for exactly one session. Only owner approval enables input.
/// The original expiry, session and history permission never change.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestGrant {
    pub identity: Identity,
    pub control_allowed: bool,
    pub control_requested: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contact {
    pub name: String,
    pub addr: EndpointAddr,
}

/// Approved applications can list hosts and use scoped terminal and directory
/// requests. All administrative operations require the owner key.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Control {
    Status,
    Sessions,
    /// Owner-only view of inbound grants for one currently hosted session.
    Sharing {
        session: SessionId,
    },
    Hosts,
    /// Synchronize with the host. A cached entry never proves current membership.
    #[cfg(feature = "directory")]
    Directory {
        host: EndpointId,
    },
    /// Wait for the visible session set or device grant to change, then refresh.
    #[cfg(feature = "directory")]
    WatchDirectory {
        host: EndpointId,
        since: [u8; 32],
    },
    /// Owner-only last-known metadata, never a fallback for a rejected refresh.
    #[cfg(feature = "directory")]
    CachedDirectory {
        host: EndpointId,
    },
    Invite {
        name: String,
        grant: Grant,
        ttl: u64,
        automatic: bool,
    },
    /// Share exactly one session without permanent enrollment or file access.
    /// The ticket is one-shot and expires within five minutes.
    /// `write` permits control requests; each still needs owner approval.
    Share {
        name: String,
        session: SessionId,
        #[serde(default)]
        write: bool,
        ttl: u64,
    },
    /// Create a temporary guest invitation with explicit history consent.
    /// `write` permits requests for control; it does not approve them.
    ShareHistory {
        name: String,
        session: SessionId,
        #[serde(default)]
        write: bool,
        #[serde(default)]
        history: bool,
        ttl: u64,
    },
    /// Ask a shared host for control. Its owner must approve separately.
    RequestGuestControl {
        host: EndpointId,
    },
    /// Approve a pending request, or withdraw input permission.
    /// Approval hands control away from other guests, never permanent devices.
    ApproveGuestControl {
        id: EndpointId,
        write: bool,
    },
    RevokeGuest {
        id: EndpointId,
    },
    /// Invalidate an unredeemed ticket without exposing its capability in status.
    RevokeInvitation {
        ticket: String,
    },
    Redeem {
        ticket: String,
        name: String,
    },
    Approve {
        id: EndpointId,
    },
    Deny {
        id: EndpointId,
    },
    SetDevice {
        id: EndpointId,
        identity: Identity,
    },
    SetApp {
        id: EndpointId,
        identity: Identity,
    },
    /// Approve a dedicated local publishing key, not a remote client or device.
    /// The grant caps the sessions, expiry, writes and history the app can offer.
    /// Files are never routed to a publisher. Revoke with `RevokeApp`.
    SetPublisher {
        id: EndpointId,
        identity: Identity,
    },
    RevokeDevice {
        id: EndpointId,
    },
    RevokeApp {
        id: EndpointId,
    },
    Disconnect {
        id: Uuid,
    },
    Remember {
        id: EndpointId,
        contact: Contact,
    },
    Forget {
        id: EndpointId,
    },
    Remote {
        host: EndpointId,
        session: Option<SessionId>,
        request: Request,
    },
    Discover,
    Tailnet,
    /// Ask a host to validate this device against its own local tailnet policy.
    JoinTailnet {
        contact: Contact,
    },
    /// Owner-only coordinated enrollment, revocation, presence and discovery view.
    DeviceReport,
    /// Wait for that complete view to change. Never grants access.
    WatchDeviceReport {
        since: [u8; 32],
    },
}

impl Control {
    /// Operations that can wait for a remote host must not occupy owner-only capacity.
    fn uses_data_capacity(&self) -> bool {
        match self {
            Self::Remote { .. } | Self::WatchDeviceReport { .. } => true,
            #[cfg(feature = "directory")]
            Self::Directory { .. } | Self::WatchDirectory { .. } | Self::CachedDirectory { .. } => {
                true
            }
            _ => false,
        }
    }
}
