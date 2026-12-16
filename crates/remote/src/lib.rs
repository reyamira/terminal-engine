//! Native remote sessions. The host owns the PTYs independently of any connection.
//! Only pair trusted hosts: initial synchronization can contain native terminal data.
//! Access to a live session includes its screen and scrollback, even when document
//! capture is disabled. Peer keys are identities, not bearer tokens.
mod client;
mod files;
mod host;
mod identity;
mod network;
mod protocol;
mod replica;
mod server;

pub use client::*;
pub use files::Files;
pub use host::{Host, Launch};
pub use identity::{generate_key, read_key};
pub use iroh::{EndpointAddr, EndpointId, RelayUrl, SecretKey};
pub use network::Network;
pub use protocol::*;
pub use replica::Replica;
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
