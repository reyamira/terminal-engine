//! Explicitly enabled, peer-authorized execution of host-defined operations.
//!
//! This is a process supervisor, not an operating-system sandbox. See
//! `docs/execution.md` for the trust boundary and endpoint lifecycle.
use crate::{EndpointId, Error, Result, Uuid};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::Duration,
};

mod artifacts;
#[cfg(all(unix, feature = "delivery-store"))]
mod durable;
mod group;
mod policy;
mod process;
mod service;
mod transport;

pub use artifacts::ArtifactManifest;
pub use group::{
    CommandOutcome, CommandReport, Coordinator, CoordinatorLimits, HostPlan, HostReport, StopReason,
};
pub use service::{Server, Service};
pub use transport::Client;

/// Separate from terminal access: ordinary terminal endpoints never advertise it.
/// Version 2 adds Interrupted results, which version 1 cannot decode.
pub const ALPN: &[u8] = b"terminal-engine/execution/2";
pub const ARTIFACT_CHUNK: usize = 64 * 1024;
/// Maximum artifact size whose worst-case JSON range manifest fits one reply.
/// Each 32-byte digest needs at most 130 JSON bytes, including its separator.
pub const MAX_ARTIFACT_SIZE: u64 = ((crate::MAX_FRAME - 4096) / 130) as u64 * ARTIFACT_CHUNK as u64;
/// Maximum per-pipe capture fitting a result reply with both pipes present.
/// JSON byte arrays need at most four bytes per byte. Reserve metadata space.
pub const MAX_OUTPUT_BYTES: usize = (crate::MAX_FRAME - 256 * 1024) / 8;
/// Maximum metadata page fitting one reply with worst-case task fields.
pub const MAX_HISTORY_PAGE: usize = (crate::MAX_FRAME - 4096) / 512;

// JSON can expand each of 32 allowlisted 1024-byte values to six bytes per byte.
// Leave room for 64-byte parameter/operation names and the command envelope.
pub(crate) const REQUEST_FRAME: usize = 256 * 1024;

/// An argument is a host literal or an exact host-allowlisted parameter value.
#[derive(Clone, Debug)]
pub enum Argument {
    Literal(String),
    Parameter(String),
}

/// Host-only configuration. No executable, directory, environment, or argument
/// template is accepted from a remote request. The child environment starts empty.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Operation {
    pub program: PathBuf,
    pub directory: PathBuf,
    pub arguments: Vec<Argument>,
    pub parameters: BTreeMap<String, BTreeSet<String>>,
    pub environment: BTreeMap<String, String>,
    pub timeout: Duration,
    /// Paths relative to a fresh task-private directory supplied through
    /// `TERMINAL_ENGINE_ARTIFACT_DIR`, never relative to the working directory.
    pub artifacts: BTreeMap<String, PathBuf>,
}

impl Operation {
    pub fn new(program: impl Into<PathBuf>, directory: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            directory: directory.into(),
            arguments: Vec::new(),
            parameters: BTreeMap::new(),
            environment: BTreeMap::new(),
            timeout: Duration::from_secs(60),
            artifacts: BTreeMap::new(),
        }
    }
}

/// Resource ceilings apply across all peers, not once per connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Limits {
    pub workers: usize,
    pub queue: usize,
    pub history: usize,
    pub history_page: usize,
    pub history_bytes: usize,
    pub output_bytes: usize,
    pub artifact_bytes: usize,
    pub connections: usize,
    pub streams_per_connection: usize,
    /// Lifetime identities, including revoked peers whose sequences remain reserved.
    pub principals: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            workers: 2,
            queue: 32,
            history: 64,
            history_page: 128,
            history_bytes: 32 * 1024 * 1024,
            output_bytes: 256 * 1024,
            artifact_bytes: 4 * 1024 * 1024,
            connections: 16,
            streams_per_connection: 8,
            principals: 256,
        }
    }
}

impl Limits {
    /// Bounded journal admission before retention removes older completed tasks.
    /// Preserve recovery of journals accepted by the original default validator.
    pub fn recovery_tasks(&self) -> usize {
        self.workers
            .saturating_add(self.queue)
            .saturating_add(self.history)
            .max(1024 + 1024 + 32)
    }
}

/// Execution transport deadlines, independent of terminal transport settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TransportConfig {
    pub handshake_timeout: Duration,
    pub exchange_timeout: Duration,
    pub wait_timeout: Duration,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(10),
            exchange_timeout: Duration::from_secs(5),
            wait_timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Policy {
    pub operations: BTreeMap<String, Operation>,
    pub limits: Limits,
    pub transport: TransportConfig,
}

/// A local grant binds permissions to the peer key authenticated by Iroh.
/// Replacing or removing a grant cancels that peer's unfinished tasks.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Grant {
    pub operations: BTreeSet<String>,
    pub environment: bool,
    pub artifacts: bool,
    pub expires_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Command {
    /// Fresh identifier per intentional invocation.
    pub id: Uuid,
    /// Strictly increasing per peer for this supervisor, or journal lifetime when
    /// durable recovery is enabled. Grant replacement never resets this counter.
    pub sequence: u64,
    pub operation: String,
    pub parameters: BTreeMap<String, String>,
    /// Includes queue time. Must not exceed the operation's host deadline.
    pub timeout_ms: Option<u64>,
}

impl Command {
    pub fn new(operation: impl Into<String>, sequence: u64) -> Self {
        Self {
            id: Uuid::new_v4(),
            sequence,
            operation: operation.into(),
            parameters: BTreeMap::new(),
            timeout_ms: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Status {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    /// The supervisor restarted without a durable completion. Never replay it.
    Interrupted,
}

impl Status {
    pub fn finished(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Task {
    pub id: Uuid,
    pub sequence: u64,
    pub operation: String,
    pub status: Status,
    pub submitted_unix_ms: u64,
    pub started_unix_ms: Option<u64>,
    pub finished_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Capture {
    #[serde(with = "crate::protocol::binary")]
    pub bytes: Vec<u8>,
    /// True if the byte ceiling or pipe-drain deadline stopped full capture.
    pub truncated: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Artifact {
    pub name: String,
    pub size: u64,
    pub digest: crate::artifact::Id,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TaskResult {
    pub status: Status,
    pub exit_code: Option<i32>,
    pub stdout: Capture,
    pub stderr: Capture,
    pub artifacts: Vec<Artifact>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ArtifactRange {
    pub artifact: Artifact,
    pub offset: u64,
    #[serde(with = "crate::protocol::binary")]
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OperationInfo {
    pub name: String,
    pub parameters: BTreeMap<String, BTreeSet<String>>,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Environment {
    pub os: String,
    pub architecture: String,
    pub engine_version: String,
    /// Only operations permitted by the current grant; no inherited environment.
    pub operations: Vec<OperationInfo>,
    /// Effective host settings. Older version-2 hosts omit these fields.
    #[serde(default)]
    pub limits: Option<Limits>,
    #[serde(default)]
    pub transport: Option<TransportConfig>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
