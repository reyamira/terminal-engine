//! Optional device service. A device credential never crosses the application API.
//! The host checks device grants. The local broker separately checks application grants.
pub mod broker;
mod client;
#[cfg(feature = "directory")]
mod directory;
#[cfg(feature = "directory")]
pub use directory::DirectoryEntry;
pub mod discovery;
pub mod panel;
pub mod registry;
pub mod relay;
mod rpc;
mod runtime;
mod service;
pub mod tailnet;

use crate::{Access, EndpointAddr, EndpointId, Request, SessionId, Uuid};
pub use rpc::{DeviceClient, control};
use serde::{Deserialize, Serialize};
pub use service::{Config, Device, FileRoot, lock};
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
pub enum Control {
    Status,
    Sessions,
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
    Share {
        name: String,
        session: SessionId,
        write: bool,
        ttl: u64,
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
}

impl Control {
    /// Operations that can wait for a remote host must not occupy owner-only capacity.
    fn uses_data_capacity(&self) -> bool {
        match self {
            Self::Remote { .. } => true,
            #[cfg(feature = "directory")]
            Self::Directory { .. } | Self::WatchDirectory { .. } | Self::CachedDirectory { .. } => {
                true
            }
            _ => false,
        }
    }
}
