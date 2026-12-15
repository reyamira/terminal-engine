use crate::{Session, SessionOptions};
use flate2::{Decompress, FlushDecompress, Status};
use serde::{Deserialize, Serialize};

use super::envelope::{ParsedEnvelope, descriptor, parse_envelope};
use super::{
    CheckpointDescriptor, CheckpointEncoding, Compression, Error, ErrorKind, Limits, Metadata,
    RecoveredSnapshot, Result, SnapshotNativeCompatibility, check_limit, delta_error, hash,
    limit_error,
};

impl RecoveredSnapshot {
    pub fn decode(bytes: &[u8], base: Option<&Self>, limits: &Limits) -> Result<Self> {
        Self::decode_parsed(parse_envelope(bytes, limits)?, bytes.len(), base, limits)
    }

    fn decode_parsed(
        parsed: ParsedEnvelope<'_>,
        encoded_bytes: usize,
        base: Option<&Self>,
        limits: &Limits,
    ) -> Result<Self> {
        let header = parsed.header;
        if header.native != SnapshotNativeCompatibility::current()? {
            return Err(Error::new(
                ErrorKind::IncompatibleNative,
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
                        Error::new(
                            ErrorKind::MissingBase,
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
        if header.compression == Compression::None && parsed.payload.len() != payload_len {
            return Err(Error::new(
                ErrorKind::InvalidEnvelope,
                "payload length differs",
            ));
        }
        let mut snapshot = Vec::new();
        snapshot
            .try_reserve_exact(parsed.snapshot_len)
            .map_err(|e| limit_error(e.to_string()))?;
        if let Some(base) = base_bytes {
            snapshot.extend_from_slice(&base[..prefix]);
        }
        match header.compression {
            Compression::None => {
                snapshot.extend_from_slice(parsed.payload);
            }
            Compression::Zlib => {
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
                        .map_err(|e| Error::new(ErrorKind::Compression, e.to_string()))?;
                    let count = (decoder.total_out() - output_offset) as usize;
                    if count > remaining {
                        return Err(limit_error("decompressed payload exceeds declared length"));
                    }
                    snapshot.extend_from_slice(&chunk[..count]);
                    remaining -= count;
                    if status == Status::StreamEnd {
                        if remaining != 0 || decoder.total_in() as usize != parsed.payload.len() {
                            return Err(Error::new(
                                ErrorKind::Compression,
                                "payload length differs or trailing compressed bytes",
                            ));
                        }
                        break;
                    }
                    if count == 0 && decoder.total_in() as usize == input_offset {
                        return Err(Error::new(
                            ErrorKind::Compression,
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
            return Err(Error::new(
                ErrorKind::Integrity,
                "reconstructed snapshot checksum differs",
            ));
        }
        let descriptor = descriptor(&header, parsed.digest, encoded_bytes, snapshot.len());
        Ok(Self {
            snapshot,
            native: header.native,
            metadata: header.session,
            descriptor,
            continuation: header.continuation,
        })
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }
    pub fn descriptor(&self) -> &CheckpointDescriptor {
        &self.descriptor
    }
    pub fn native_snapshot(&self) -> &[u8] {
        &self.snapshot
    }

    pub fn continuation(&self) -> Option<&crate::CheckpointContinuation> {
        self.continuation.as_ref()
    }

    /// Apply current host policy. Historical metadata never restores permissions,
    /// process ownership, PID, live intelligence, or the original session identity.
    pub fn restore(&self, options: SessionOptions) -> Result<Session> {
        let restored = match &self.continuation {
            Some(continuation) => {
                Session::restore_with_continuation(&self.snapshot, continuation, options)
            }
            None => Session::restore(&self.snapshot, options),
        };
        restored.map_err(|e| Error::new(ErrorKind::NativeSnapshot, e.to_string()))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecoveryDiagnostic {
    /// Zero-based position in the host's oldest-to-newest candidate stream.
    pub candidate: usize,
    pub error: Error,
}

#[derive(Debug)]
pub struct Recovery {
    pub snapshot: Option<RecoveredSnapshot>,
    pub diagnostics: Vec<RecoveryDiagnostic>,
    pub candidates_examined: usize,
}

/// Recover the latest intact checkpoint from one session's linear chain.
/// A rejected candidate leaves the last good base available. A later full
/// checkpoint can recover after a broken chain. Input must be oldest to newest.
/// Envelope recovery does not validate native content; `restore` performs that step.
pub fn recover<'a>(candidates: impl IntoIterator<Item = &'a [u8]>, limits: &Limits) -> Recovery {
    let mut report = Recovery {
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
                return Err(Error::new(
                    ErrorKind::InvalidEnvelope,
                    "recovery candidate belongs to another session",
                ));
            }
            RecoveredSnapshot::decode_parsed(parsed, bytes.len(), report.snapshot.as_ref(), limits)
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
