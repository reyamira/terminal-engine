//! Host-stored, trusted session checkpoints. No filesystem or process lifecycle access.
//!
//! SHA-256 detects accidental corruption; it does not authenticate a checkpoint.
//! Decode limits bound envelope, decompression, and delta reconstruction sizes, not
//! native terminal allocations. Only restore snapshots from a trusted producer.
//! The host owns durable writes, permissions, encryption, ordering, and restart.

use crate::{Session, SessionId, SessionOptions};
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::Write,
};

const MAGIC: &[u8; 8] = b"TERMCP01";
const VERSION: u16 = 1;
const PREFIX_LEN: usize = 30;
const DIGEST_LEN: usize = 32;

pub type CheckpointDigest = [u8; DIGEST_LEN];
pub type PersistenceResult<T> = Result<T, PersistenceError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistenceErrorKind {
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
pub struct PersistenceError {
    pub kind: PersistenceErrorKind,
    pub message: String,
}

impl PersistenceError {
    fn new(kind: PersistenceErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for PersistenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for PersistenceError {}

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
    pub fn current() -> PersistenceResult<Self> {
        Ok(Self {
            version: libghostty_vt::build_info::version_string()
                .to_bytes()
                .to_vec(),
            build: libghostty_vt::build_info::build_version()
                .map_err(|e| {
                    PersistenceError::new(PersistenceErrorKind::IncompatibleNative, e.to_string())
                })?
                .to_vec(),
            pointer_width: usize::BITS,
            little_endian: cfg!(target_endian = "little"),
            png: cfg!(feature = "png"),
        })
    }
}

/// Historical observations only. These fields never grant access or restart a process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPersistenceMetadata {
    pub source_session_id: SessionId,
    pub captured_at_unix_ms: u64,
    pub title: String,
    pub cwd: Option<String>,
    pub source_kind: String,
    pub exit_code: Option<i32>,
    /// Host-defined labels. Do not store credentials here.
    pub labels: BTreeMap<String, String>,
}

impl SessionPersistenceMetadata {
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
pub enum CheckpointCompression {
    None,
    Zlib,
}

#[derive(Clone, Debug)]
pub struct PersistenceLimits {
    pub max_envelope_bytes: usize,
    pub max_metadata_bytes: usize,
    pub max_snapshot_bytes: usize,
    pub max_chain_depth: u32,
    pub max_recovery_candidates: usize,
    /// Total reconstructed bytes across one recovery scan, including rejected candidates.
    pub max_recovery_bytes: u64,
}

impl Default for PersistenceLimits {
    fn default() -> Self {
        Self {
            max_envelope_bytes: 64 * 1024 * 1024,
            max_metadata_bytes: 64 * 1024,
            max_snapshot_bytes: 256 * 1024 * 1024,
            max_chain_depth: 16,
            max_recovery_candidates: 128,
            max_recovery_bytes: 1024 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PersistenceOptions {
    pub compression: CheckpointCompression,
    /// Zero produces only full snapshots. Reaching this depth starts a new full snapshot.
    pub max_incremental_depth: u32,
    pub limits: PersistenceLimits,
}

impl Default for PersistenceOptions {
    fn default() -> Self {
        Self {
            compression: CheckpointCompression::Zlib,
            max_incremental_depth: 8,
            limits: PersistenceLimits::default(),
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
    session: SessionPersistenceMetadata,
    compression: CheckpointCompression,
    encoding: CheckpointEncoding,
    depth: u32,
    snapshot_digest: CheckpointDigest,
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
pub struct SessionCheckpoint {
    bytes: Vec<u8>,
    descriptor: CheckpointDescriptor,
}

impl SessionCheckpoint {
    /// Native capture may allocate before checking the serialized size limit.
    /// Pass only a successfully stored base if this checkpoint will be incremental.
    pub fn capture(
        session: &mut Session,
        metadata: SessionPersistenceMetadata,
        base: Option<&RecoveredSessionSnapshot>,
        options: &PersistenceOptions,
    ) -> PersistenceResult<Self> {
        if metadata.source_session_id != session.id() {
            return Err(PersistenceError::new(
                PersistenceErrorKind::InvalidEnvelope,
                "metadata belongs to another session",
            ));
        }
        let snapshot = session
            .snapshot()
            .map_err(|e| PersistenceError::new(PersistenceErrorKind::NativeSnapshot, e))?;
        Self::encode(&snapshot, metadata, base, options)
    }

    /// Wrap a trusted native snapshot. Native validity is checked when restoring it.
    pub fn encode(
        snapshot: &[u8],
        metadata: SessionPersistenceMetadata,
        base: Option<&RecoveredSessionSnapshot>,
        options: &PersistenceOptions,
    ) -> PersistenceResult<Self> {
        check_limit(
            snapshot.len(),
            options.limits.max_snapshot_bytes,
            "snapshot",
        )?;
        if snapshot.is_empty() {
            return Err(PersistenceError::new(
                PersistenceErrorKind::NativeSnapshot,
                "snapshot is empty",
            ));
        }
        let native = SnapshotNativeCompatibility::current()?;
        let mut encoding = CheckpointEncoding::Full;
        let mut depth = 0;
        let mut payload = snapshot;
        if let Some(base) = base.filter(|base| {
            base.metadata.source_session_id == metadata.source_session_id
                && base.native == native
                && base.descriptor.depth
                    < options
                        .max_incremental_depth
                        .min(options.limits.max_chain_depth)
        }) {
            let prefix = snapshot
                .iter()
                .zip(&base.snapshot)
                .take_while(|(a, b)| a == b)
                .count();
            let suffix = snapshot[prefix..]
                .iter()
                .rev()
                .zip(base.snapshot[prefix..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            if prefix + suffix > 0 {
                encoding = CheckpointEncoding::Incremental {
                    base: base.descriptor.digest,
                    prefix,
                    suffix,
                };
                depth = base.descriptor.depth + 1;
                payload = &snapshot[prefix..snapshot.len() - suffix];
            }
        }
        let header = EnvelopeMetadata {
            native,
            session: metadata,
            compression: options.compression,
            encoding,
            depth,
            snapshot_digest: hash(snapshot),
        };
        let metadata = serde_json::to_vec(&header).map_err(|e| {
            PersistenceError::new(PersistenceErrorKind::InvalidEnvelope, e.to_string())
        })?;
        check_limit(
            metadata.len(),
            options.limits.max_metadata_bytes.min(u32::MAX as usize),
            "metadata",
        )?;
        let fixed_size = PREFIX_LEN
            .checked_add(metadata.len())
            .and_then(|n| n.checked_add(DIGEST_LEN))
            .ok_or_else(|| limit_error("envelope size overflow"))?;
        check_limit(fixed_size, options.limits.max_envelope_bytes, "envelope")?;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes()); // encoded payload length
        bytes.extend_from_slice(&(snapshot.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&metadata);
        let payload_limit = options.limits.max_envelope_bytes - fixed_size;
        match options.compression {
            CheckpointCompression::None => {
                check_limit(payload.len(), payload_limit, "payload")?;
                bytes.extend_from_slice(payload);
            }
            CheckpointCompression::Zlib => {
                let mut writer = LimitedWriter {
                    bytes: &mut bytes,
                    remaining: payload_limit,
                };
                let mut encoder = ZlibEncoder::new(&mut writer, Compression::default());
                encoder.write_all(payload).map_err(compression_error)?;
                encoder.finish().map_err(compression_error)?;
            }
        }
        let payload_len = bytes.len() - PREFIX_LEN - metadata.len();
        bytes[14..22].copy_from_slice(&(payload_len as u64).to_le_bytes());
        let digest = hash(&bytes);
        bytes.extend_from_slice(&digest);
        let descriptor = descriptor(&header, digest, bytes.len(), snapshot.len());
        Ok(Self { bytes, descriptor })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
    pub fn descriptor(&self) -> &CheckpointDescriptor {
        &self.descriptor
    }
}

/// Verified and reconstructed native bytes. Restoration always creates a new replay session.
#[derive(Debug)]
pub struct RecoveredSessionSnapshot {
    snapshot: Vec<u8>,
    native: SnapshotNativeCompatibility,
    metadata: SessionPersistenceMetadata,
    descriptor: CheckpointDescriptor,
}

impl RecoveredSessionSnapshot {
    pub fn decode(
        bytes: &[u8],
        base: Option<&Self>,
        limits: &PersistenceLimits,
    ) -> PersistenceResult<Self> {
        Self::decode_parsed(parse_envelope(bytes, limits)?, bytes.len(), base, limits)
    }

    fn decode_parsed(
        parsed: ParsedEnvelope<'_>,
        encoded_bytes: usize,
        base: Option<&Self>,
        limits: &PersistenceLimits,
    ) -> PersistenceResult<Self> {
        let header = parsed.header;
        if header.native != SnapshotNativeCompatibility::current()? {
            return Err(PersistenceError::new(
                PersistenceErrorKind::IncompatibleNative,
                "native snapshot build or features differ",
            ));
        }
        check_limit(
            header.depth as usize,
            limits.max_chain_depth as usize,
            "checkpoint depth",
        )?;
        let (prefix, suffix, base_bytes) = match &header.encoding {
            CheckpointEncoding::Full if header.depth == 0 => (0, 0, None),
            CheckpointEncoding::Full => return Err(delta_error("full snapshot has nonzero depth")),
            CheckpointEncoding::Incremental {
                base: digest,
                prefix,
                suffix,
            } => {
                let base = base
                    .filter(|base| base.descriptor.digest == *digest)
                    .ok_or_else(|| {
                        PersistenceError::new(
                            PersistenceErrorKind::MissingBase,
                            "required base checkpoint is unavailable",
                        )
                    })?;
                if base.native != header.native
                    || base.metadata.source_session_id != header.session.source_session_id
                    || base.descriptor.depth.checked_add(1) != Some(header.depth)
                {
                    return Err(delta_error("base identity or depth differs"));
                }
                let shared = prefix
                    .checked_add(*suffix)
                    .ok_or_else(|| delta_error("shared length overflow"))?;
                if shared > base.snapshot.len() || shared > parsed.snapshot_len {
                    return Err(delta_error("shared ranges exceed snapshot bounds"));
                }
                (*prefix, *suffix, Some(base.snapshot.as_slice()))
            }
        };
        let payload_len = parsed.snapshot_len - prefix - suffix;
        let mut snapshot = Vec::new();
        snapshot
            .try_reserve_exact(parsed.snapshot_len)
            .map_err(|e| limit_error(e.to_string()))?;
        if let Some(base) = base_bytes {
            snapshot.extend_from_slice(&base[..prefix]);
        }
        match header.compression {
            CheckpointCompression::None => {
                if parsed.payload.len() != payload_len {
                    return Err(PersistenceError::new(
                        PersistenceErrorKind::InvalidEnvelope,
                        "payload length differs",
                    ));
                }
                snapshot.extend_from_slice(parsed.payload);
            }
            CheckpointCompression::Zlib => {
                let mut decoder = Decompress::new(true);
                let mut chunk = [0u8; 8192];
                let mut remaining = payload_len;
                loop {
                    let input_offset = decoder.total_in() as usize;
                    let output_offset = decoder.total_out();
                    let available = chunk.len().min(remaining.saturating_add(1));
                    let status = decoder
                        .decompress(
                            &parsed.payload[input_offset..],
                            &mut chunk[..available],
                            FlushDecompress::None,
                        )
                        .map_err(|e| {
                            PersistenceError::new(PersistenceErrorKind::Compression, e.to_string())
                        })?;
                    let count = (decoder.total_out() - output_offset) as usize;
                    if count > remaining {
                        return Err(limit_error("decompressed payload exceeds declared length"));
                    }
                    snapshot.extend_from_slice(&chunk[..count]);
                    remaining -= count;
                    if status == Status::StreamEnd {
                        if remaining != 0 || decoder.total_in() as usize != parsed.payload.len() {
                            return Err(PersistenceError::new(
                                PersistenceErrorKind::Compression,
                                "payload length differs or trailing compressed bytes",
                            ));
                        }
                        break;
                    }
                    if count == 0 && decoder.total_in() as usize == input_offset {
                        return Err(PersistenceError::new(
                            PersistenceErrorKind::Compression,
                            "truncated compressed payload",
                        ));
                    }
                }
            }
        }
        if let Some(base) = base_bytes {
            snapshot.extend_from_slice(&base[base.len() - suffix..]);
        }
        if hash(&snapshot) != header.snapshot_digest {
            return Err(PersistenceError::new(
                PersistenceErrorKind::Integrity,
                "reconstructed snapshot checksum differs",
            ));
        }
        let descriptor = descriptor(&header, parsed.digest, encoded_bytes, snapshot.len());
        Ok(Self {
            snapshot,
            native: header.native,
            metadata: header.session,
            descriptor,
        })
    }

    pub fn metadata(&self) -> &SessionPersistenceMetadata {
        &self.metadata
    }
    pub fn descriptor(&self) -> &CheckpointDescriptor {
        &self.descriptor
    }
    pub fn native_snapshot(&self) -> &[u8] {
        &self.snapshot
    }

    /// Apply current host policy. Historical metadata never restores permissions,
    /// process ownership, PID, live intelligence, or the original session identity.
    pub fn restore(&self, options: SessionOptions) -> PersistenceResult<Session> {
        Session::restore(&self.snapshot, options)
            .map_err(|e| PersistenceError::new(PersistenceErrorKind::NativeSnapshot, e))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecoveryDiagnostic {
    /// Zero-based position in the host's oldest-to-newest candidate stream.
    pub candidate: usize,
    pub error: PersistenceError,
}

#[derive(Debug)]
pub struct SessionRecovery {
    pub snapshot: Option<RecoveredSessionSnapshot>,
    pub diagnostics: Vec<RecoveryDiagnostic>,
    pub candidates_examined: usize,
}

/// Recover the latest intact checkpoint from one session's linear chain.
/// A rejected candidate leaves the last good base available. A later full
/// checkpoint can recover after a broken chain. Input must be oldest to newest.
/// Envelope recovery does not validate native content; `restore` performs that step.
pub fn recover_session_checkpoints<'a>(
    candidates: impl IntoIterator<Item = &'a [u8]>,
    limits: &PersistenceLimits,
) -> SessionRecovery {
    let mut report = SessionRecovery {
        snapshot: None,
        diagnostics: Vec::new(),
        candidates_examined: 0,
    };
    let mut decoded_bytes = 0u64;
    for (candidate, bytes) in candidates.into_iter().enumerate() {
        if candidate >= limits.max_recovery_candidates {
            report.diagnostics.push(RecoveryDiagnostic {
                candidate,
                error: limit_error("recovery candidate limit reached"),
            });
            break;
        }
        report.candidates_examined += 1;
        let result = parse_envelope(bytes, limits).and_then(|parsed| {
            decoded_bytes = decoded_bytes
                .checked_add(parsed.snapshot_len as u64)
                .ok_or_else(|| limit_error("recovery byte count overflow"))?;
            if decoded_bytes > limits.max_recovery_bytes {
                return Err(limit_error("recovery byte limit reached"));
            }
            if report.snapshot.as_ref().is_some_and(|base| {
                base.metadata.source_session_id != parsed.header.session.source_session_id
            }) {
                return Err(PersistenceError::new(
                    PersistenceErrorKind::InvalidEnvelope,
                    "recovery candidate belongs to another session",
                ));
            }
            RecoveredSessionSnapshot::decode_parsed(
                parsed,
                bytes.len(),
                report.snapshot.as_ref(),
                limits,
            )
        });
        match result {
            Ok(snapshot) => report.snapshot = Some(snapshot),
            Err(error) => {
                let exhausted = decoded_bytes > limits.max_recovery_bytes;
                report
                    .diagnostics
                    .push(RecoveryDiagnostic { candidate, error });
                if exhausted {
                    break;
                }
            }
        }
    }
    report
}

/// Hard catalog budgets. Required bases may be older than `max_age_ms`.
#[derive(Clone, Debug)]
pub struct PersistenceRetention {
    pub max_checkpoints: usize,
    pub max_encoded_bytes: u64,
    pub max_age_ms: Option<u64>,
}

impl Default for PersistenceRetention {
    fn default() -> Self {
        Self {
            max_checkpoints: 32,
            max_encoded_bytes: 512 * 1024 * 1024,
            max_age_ms: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRetentionPlan {
    pub keep: Vec<CheckpointDigest>,
    pub remove: Vec<CheckpointDigest>,
}

impl PersistenceRetention {
    /// Prefer newer recoverable checkpoints and retain their full dependency closure.
    /// If a complete chain cannot fit, skip it. This can select an empty catalog.
    /// The host applies removals only after its catalog update is durable.
    pub fn plan(
        &self,
        catalog: &[CheckpointDescriptor],
        now_unix_ms: u64,
    ) -> PersistenceResult<CheckpointRetentionPlan> {
        let mut indices = BTreeMap::new();
        for (index, checkpoint) in catalog.iter().enumerate() {
            if indices.insert(checkpoint.digest, index).is_some() {
                return Err(PersistenceError::new(
                    PersistenceErrorKind::InvalidEnvelope,
                    "duplicate checkpoint in retention catalog",
                ));
            }
        }
        let mut keep = BTreeSet::new();
        let mut used_bytes = 0u64;
        for index in (0..catalog.len()).rev() {
            if keep.contains(&index) {
                continue;
            }
            if self.max_age_ms.is_some_and(|age| {
                now_unix_ms.saturating_sub(catalog[index].captured_at_unix_ms) > age
            }) {
                continue;
            }
            let mut additions = Vec::new();
            let mut next = index;
            let mut complete = true;
            loop {
                if keep.contains(&next) {
                    break;
                }
                additions.push(next);
                let Some(base) = catalog[next].base else {
                    if catalog[next].depth != 0 {
                        return Err(delta_error("full catalog entry has nonzero depth"));
                    }
                    break;
                };
                let Some(&parent) = indices.get(&base) else {
                    complete = false;
                    break;
                };
                if parent >= next
                    || catalog[parent].source_session_id != catalog[next].source_session_id
                    || catalog[parent].depth.checked_add(1) != Some(catalog[next].depth)
                {
                    return Err(delta_error(
                        "retention dependencies are not an ordered session chain",
                    ));
                }
                next = parent;
            }
            if !complete || additions.len() > self.max_checkpoints.saturating_sub(keep.len()) {
                continue;
            }
            let Some(additional_bytes) = additions.iter().try_fold(0u64, |total, &i| {
                total.checked_add(catalog[i].encoded_bytes)
            }) else {
                continue;
            };
            let Some(total) = used_bytes.checked_add(additional_bytes) else {
                continue;
            };
            if total > self.max_encoded_bytes {
                continue;
            }
            used_bytes = total;
            keep.extend(additions);
        }
        let mut plan = CheckpointRetentionPlan {
            keep: Vec::new(),
            remove: Vec::new(),
        };
        for (index, checkpoint) in catalog.iter().enumerate() {
            if keep.contains(&index) {
                plan.keep.push(checkpoint.digest);
            } else {
                plan.remove.push(checkpoint.digest);
            }
        }
        Ok(plan)
    }
}

struct ParsedEnvelope<'a> {
    header: EnvelopeMetadata,
    payload: &'a [u8],
    snapshot_len: usize,
    digest: CheckpointDigest,
}

fn parse_envelope<'a>(
    bytes: &'a [u8],
    limits: &PersistenceLimits,
) -> PersistenceResult<ParsedEnvelope<'a>> {
    check_limit(bytes.len(), limits.max_envelope_bytes, "envelope")?;
    if bytes.len() < PREFIX_LEN + DIGEST_LEN || &bytes[..8] != MAGIC {
        return Err(PersistenceError::new(
            PersistenceErrorKind::InvalidEnvelope,
            "missing checkpoint header",
        ));
    }
    let version = u16::from_le_bytes(bytes[8..10].try_into().unwrap());
    if version != VERSION {
        return Err(PersistenceError::new(
            PersistenceErrorKind::UnsupportedVersion,
            format!("unsupported envelope version {version}"),
        ));
    }
    let metadata_len = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    check_limit(metadata_len, limits.max_metadata_bytes, "metadata")?;
    let payload_len = usize::try_from(u64::from_le_bytes(bytes[14..22].try_into().unwrap()))
        .map_err(|_| limit_error("encoded size exceeds address space"))?;
    let snapshot_len = usize::try_from(u64::from_le_bytes(bytes[22..30].try_into().unwrap()))
        .map_err(|_| limit_error("snapshot size exceeds address space"))?;
    check_limit(snapshot_len, limits.max_snapshot_bytes, "snapshot")?;
    if snapshot_len == 0 {
        return Err(PersistenceError::new(
            PersistenceErrorKind::InvalidEnvelope,
            "snapshot is empty",
        ));
    }
    let payload_start = PREFIX_LEN
        .checked_add(metadata_len)
        .ok_or_else(|| limit_error("metadata size overflow"))?;
    let digest_start = payload_start
        .checked_add(payload_len)
        .ok_or_else(|| limit_error("payload size overflow"))?;
    if digest_start.checked_add(DIGEST_LEN) != Some(bytes.len()) {
        return Err(PersistenceError::new(
            PersistenceErrorKind::InvalidEnvelope,
            "truncated envelope or trailing bytes",
        ));
    }
    let digest: CheckpointDigest = bytes[digest_start..].try_into().unwrap();
    if hash(&bytes[..digest_start]) != digest {
        return Err(PersistenceError::new(
            PersistenceErrorKind::Integrity,
            "envelope checksum differs",
        ));
    }
    let header = serde_json::from_slice(&bytes[PREFIX_LEN..payload_start])
        .map_err(|e| PersistenceError::new(PersistenceErrorKind::InvalidEnvelope, e.to_string()))?;
    Ok(ParsedEnvelope {
        header,
        payload: &bytes[payload_start..digest_start],
        snapshot_len,
        digest,
    })
}

fn descriptor(
    header: &EnvelopeMetadata,
    digest: CheckpointDigest,
    encoded_bytes: usize,
    snapshot_bytes: usize,
) -> CheckpointDescriptor {
    CheckpointDescriptor {
        digest,
        base: match header.encoding {
            CheckpointEncoding::Full => None,
            CheckpointEncoding::Incremental { base, .. } => Some(base),
        },
        encoded_bytes: encoded_bytes as u64,
        snapshot_bytes: snapshot_bytes as u64,
        captured_at_unix_ms: header.session.captured_at_unix_ms,
        source_session_id: header.session.source_session_id,
        depth: header.depth,
    }
}

fn hash(bytes: &[u8]) -> CheckpointDigest {
    Sha256::digest(bytes).into()
}
fn limit_error(message: impl Into<String>) -> PersistenceError {
    PersistenceError::new(PersistenceErrorKind::LimitExceeded, message)
}
fn delta_error(message: impl Into<String>) -> PersistenceError {
    PersistenceError::new(PersistenceErrorKind::InvalidDelta, message)
}
fn compression_error(error: std::io::Error) -> PersistenceError {
    let kind = if error.kind() == std::io::ErrorKind::OutOfMemory {
        PersistenceErrorKind::LimitExceeded
    } else {
        PersistenceErrorKind::Compression
    };
    PersistenceError::new(kind, error.to_string())
}
fn check_limit(actual: usize, limit: usize, label: &str) -> PersistenceResult<()> {
    if actual > limit {
        Err(limit_error(format!(
            "{label} exceeds configured byte/count limit"
        )))
    } else {
        Ok(())
    }
}

struct LimitedWriter<'a> {
    bytes: &'a mut Vec<u8>,
    remaining: usize,
}
impl Write for LimitedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                "compressed checkpoint exceeds envelope limit",
            ));
        }
        self.bytes
            .try_reserve(bytes.len())
            .map_err(std::io::Error::other)?;
        self.bytes.extend_from_slice(bytes);
        self.remaining -= bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
