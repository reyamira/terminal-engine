//! Host-stored, trusted session checkpoints. No filesystem or process lifecycle access.
//!
//! SHA-256 detects accidental corruption; it does not authenticate a checkpoint.
//! Decode limits bound envelope, decompression, and delta reconstruction sizes, not
//! native terminal allocations. Only restore snapshots from a trusted producer.
//! The host owns durable writes, permissions, encryption, ordering, and restart.

use crate::{Session, SessionId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt};

mod checkpoint;
mod envelope;
mod recovery;
mod retention;

pub use recovery::{Recovery, RecoveryDiagnostic, recover};
pub use retention::{Retention, RetentionPlan};

const MAGIC: &[u8; 8] = b"TERMCP01";
const VERSION: u16 = 2;
const PREFIX_LEN: usize = 30;
const DIGEST_LEN: usize = 32;

pub type CheckpointDigest = [u8; DIGEST_LEN];
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorKind {
    InvalidEnvelope,
    UnsupportedVersion,
    IncompatibleNative,
    Integrity,
    LimitExceeded,
    Compression,
    MissingBase,
    InvalidDelta,
    NativeSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for Error {}

/// Exact native build identity: the native snapshot format has no ABI guarantee.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotNativeCompatibility {
    pub version: Vec<u8>,
    pub build: Vec<u8>,
    pub pointer_width: u32,
    pub little_endian: bool,
    pub png: bool,
}

impl SnapshotNativeCompatibility {
    pub fn current() -> Result<Self> {
        Ok(Self {
            version: libghostty_vt::build_info::version_string()
                .to_bytes()
                .to_vec(),
            build: libghostty_vt::build_info::build_version()
                .map_err(|e| Error::new(ErrorKind::IncompatibleNative, e.to_string()))?
                .to_vec(),
            pointer_width: usize::BITS,
            little_endian: cfg!(target_endian = "little"),
            png: cfg!(feature = "png"),
        })
    }
}

/// Historical observations only. These fields never grant access or restart a process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    pub source_session_id: SessionId,
    pub captured_at_unix_ms: u64,
    pub title: String,
    pub cwd: Option<String>,
    pub source_kind: String,
    pub exit_code: Option<i32>,
    /// Host-defined labels. Do not store credentials here.
    pub labels: BTreeMap<String, String>,
}

impl Metadata {
    pub fn capture(session: &Session, captured_at_unix_ms: u64) -> Self {
        let info = session.info();
        Self {
            source_session_id: info.id,
            captured_at_unix_ms,
            title: info.title,
            cwd: info.cwd,
            source_kind: info.kind.into(),
            exit_code: info.exit_code,
            labels: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compression {
    None,
    Zlib,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub max_envelope_bytes: usize,
    pub max_metadata_bytes: usize,
    /// Trusted producer and reader policy for opaque continuation metadata.
    /// Metadata and envelope limits also apply to its serialized representation.
    pub continuation: crate::CheckpointContinuationLimits,
    pub max_snapshot_bytes: usize,
    pub max_chain_depth: u32,
    pub max_recovery_candidates: usize,
    /// Total reconstructed bytes across one recovery scan, including rejected candidates.
    pub max_recovery_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_envelope_bytes: 64 * 1024 * 1024,
            max_metadata_bytes: 64 * 1024,
            continuation: crate::CheckpointContinuationLimits::default(),
            max_snapshot_bytes: 256 * 1024 * 1024,
            max_chain_depth: 16,
            max_recovery_candidates: 128,
            max_recovery_bytes: 1024 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Options {
    pub compression: Compression,
    /// Zero produces only full snapshots. Reaching this depth starts a new full snapshot.
    pub max_incremental_depth: u32,
    pub limits: Limits,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            compression: Compression::Zlib,
            max_incremental_depth: 8,
            limits: Limits::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CheckpointEncoding {
    Full,
    /// Replace the middle of the base, retaining its common prefix and suffix.
    Incremental {
        base: CheckpointDigest,
        prefix: usize,
        suffix: usize,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvelopeMetadata {
    native: SnapshotNativeCompatibility,
    session: Metadata,
    compression: Compression,
    encoding: CheckpointEncoding,
    depth: u32,
    snapshot_digest: CheckpointDigest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation: Option<crate::CheckpointContinuation>,
}

/// A catalog entry. Retention plans require entries in oldest-to-newest order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointDescriptor {
    pub digest: CheckpointDigest,
    pub base: Option<CheckpointDigest>,
    pub encoded_bytes: u64,
    pub snapshot_bytes: u64,
    pub captured_at_unix_ms: u64,
    pub source_session_id: SessionId,
    pub depth: u32,
}

/// An immutable envelope ready for an atomic, durable host write.
#[derive(Debug)]
pub struct Checkpoint {
    bytes: Vec<u8>,
    descriptor: CheckpointDescriptor,
}

/// Verified and reconstructed native bytes. Restoration always creates a new replay session.
#[derive(Debug)]
pub struct RecoveredSnapshot {
    snapshot: Vec<u8>,
    native: SnapshotNativeCompatibility,
    metadata: Metadata,
    descriptor: CheckpointDescriptor,
    continuation: Option<crate::CheckpointContinuation>,
}

fn hash(bytes: &[u8]) -> CheckpointDigest {
    Sha256::digest(bytes).into()
}
fn limit_error(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::LimitExceeded, message)
}
fn delta_error(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidDelta, message)
}
fn check_limit(actual: usize, limit: usize, label: &str) -> Result<()> {
    if actual > limit {
        Err(limit_error(format!(
            "{label} exceeds configured byte/count limit"
        )))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod compatibility;

#[cfg(test)]
mod tests;
