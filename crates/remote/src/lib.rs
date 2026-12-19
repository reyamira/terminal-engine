//! Native remote sessions. The host owns the PTYs independently of any connection.
//! Only pair trusted hosts: initial synchronization can contain native terminal data.
//! Unscoped live access includes scrollback, even with document capture disabled.
//! Session grants without history are visible-only. Peer keys identify devices.
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod artifact;
#[cfg(feature = "blobs")]
mod blobs;
mod client;
pub mod collaboration;
#[cfg(feature = "delivery-store")]
pub mod delivery;
#[cfg(feature = "device")]
pub mod device;
#[cfg(feature = "driver")]
pub mod driver;
mod engine_error;
pub mod execution;
mod files;
mod host;
mod identity;
mod images;
mod keys;
mod launch;
pub mod mobility;
mod network;
mod protocol;
pub mod recovery;
mod remote_error;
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
pub use engine_error::EngineFailure;
pub use files::Files;
pub use host::{EmbeddedHost, Host, HostConfig, HostedSessions, Launch};
pub use identity::{generate_key, read_key};
pub use iroh::{EndpointAddr, EndpointId, RelayUrl, SecretKey};
pub use keys::{KeyAction, KeyInput, PhysicalKey};
pub use launch::Capture;
pub use network::{
    ALPN as TERMINAL_ALPN, DirectRestoration, FailoverPolicy, NEGOTIATION_ALPN, Network,
    NetworkEvent, NetworkPolicy,
};
pub use protocol::*;
pub use remote_error::RemoteFailure;
pub use replica::{Replica, SyncOutcome};
pub use semantic::SemanticSubscription;
pub use server::{Active, Server, ServerConfig};
pub use terminal_engine::MouseInput;
pub use terminal_engine::SessionId;
pub use uuid::Uuid;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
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
    #[error("another attachment holds the writer lease")]
    WriterOwned,
    /// A local or host engine failure, not a connection failure to retry.
    #[error(transparent)]
    Engine(#[from] terminal_engine::Error),
    /// A checkpoint failure, not a connection failure to retry.
    #[error(transparent)]
    Persistence(#[from] terminal_engine::persistence::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<terminal_engine::automation::Error> for Error {
    fn from(error: terminal_engine::automation::Error) -> Self {
        use terminal_engine::automation::Error as AutomationError;
        match error {
            AutomationError::Session(error) | AutomationError::Driver(error) => error.into(),
            other => Self::Remote(other.to_string()),
        }
    }
}
