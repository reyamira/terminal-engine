//! Native remote sessions. The host owns the PTYs independently of any connection.
//! Only pair trusted hosts: initial synchronization can contain native terminal data.
//! Unscoped live access includes scrollback, even with document capture disabled.
//! Session grants without history are visible-only. Peer keys identify devices.
pub mod artifact;
#[cfg(feature = "blobs")]
mod blobs;
mod client;
pub mod collaboration;
#[cfg(feature = "delivery-store")]
pub mod delivery;
#[cfg(feature = "device")]
pub mod device;
pub mod execution;
mod files;
mod host;
mod identity;
mod keys;
mod launch;
pub mod mobility;
mod network;
mod protocol;
mod replica;
mod request;
mod semantic;
mod server;
#[cfg(feature = "device")]
pub mod supervisor;
pub mod target;
pub mod telemetry;
mod validation;
pub mod workspace;

pub use client::*;
pub use files::Files;
pub use host::{EmbeddedHost, Host, HostedSessions, Launch};
pub use identity::{generate_key, read_key};
pub use iroh::{EndpointAddr, EndpointId, RelayUrl, SecretKey};
pub use keys::{KeyAction, KeyInput, PhysicalKey};
pub use launch::Capture;
pub use network::{ALPN as TERMINAL_ALPN, NEGOTIATION_ALPN, Network};
pub use protocol::*;
pub use replica::Replica;
pub use semantic::SemanticSubscription;
pub use server::Active;
pub use server::Server;
pub use terminal_engine::SessionId;
pub use uuid::Uuid;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid remote request: {0}")]
    Invalid(String),
    #[error("access denied")]
    Denied,
    #[error("disconnected: {0}")]
    Disconnected(String),
    #[error("outcome uncertain; do not repeat input: {0}")]
    Uncertain(String),
    #[error("{0}")]
    Remote(String),
    #[error("remote service is busy")]
    Busy,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<terminal_engine::Error> for Error {
    fn from(err: terminal_engine::Error) -> Self {
        Self::Remote(err.to_string())
    }
}
