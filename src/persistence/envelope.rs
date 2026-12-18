use flate2::{Compression as ZlibLevel, write::ZlibEncoder};
use std::io::Write;

use super::{
    Checkpoint, CheckpointDescriptor, CheckpointDigest, CheckpointEncoding, Compression,
    DIGEST_LEN, EnvelopeMetadata, Error, ErrorKind, Limits, MAGIC, PREFIX_LEN, Result, VERSION,
    check_limit, hash, limit_error,
};

pub(super) fn encode(
    header: EnvelopeMetadata,
    payload: &[u8],
    snapshot_len: usize,
    limits: &Limits,
) -> Result<Checkpoint> {
    let fixed_size = PREFIX_LEN + DIGEST_LEN;
    check_limit(fixed_size, limits.max_envelope_bytes, "envelope")?;
    let metadata_limit = limits
        .max_metadata_bytes
        .min(u32::MAX as usize)
        .min(limits.max_envelope_bytes - fixed_size);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&VERSION.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes()); // metadata length
    bytes.extend_from_slice(&0u64.to_le_bytes()); // encoded payload length
    bytes.extend_from_slice(&(snapshot_len as u64).to_le_bytes());
    serde_json::to_writer(
        LimitedWriter {
            bytes: &mut bytes,
            remaining: metadata_limit,
        },
        &header,
    )
    .map_err(|error| {
        let kind = if error.io_error_kind() == Some(std::io::ErrorKind::OutOfMemory) {
            ErrorKind::LimitExceeded
        } else {
            ErrorKind::InvalidEnvelope
        };
        Error::new(kind, error.to_string())
    })?;
    let metadata_len = bytes.len() - PREFIX_LEN;
    bytes[10..14].copy_from_slice(&(metadata_len as u32).to_le_bytes());
    let payload_limit = limits.max_envelope_bytes - fixed_size - metadata_len;
    match header.compression {
        Compression::None => {
            check_limit(payload.len(), payload_limit, "payload")?;
            bytes.extend_from_slice(payload);
        }
        Compression::Zlib => {
            let mut writer = LimitedWriter {
                bytes: &mut bytes,
                remaining: payload_limit,
            };
            let mut encoder = ZlibEncoder::new(&mut writer, ZlibLevel::default());
            encoder.write_all(payload).map_err(compression_error)?;
            encoder.finish().map_err(compression_error)?;
        }
    }
    let payload_len = bytes.len() - PREFIX_LEN - metadata_len;
    bytes[14..22].copy_from_slice(&(payload_len as u64).to_le_bytes());
    let digest = hash(&bytes);
    bytes.extend_from_slice(&digest);
    let descriptor = descriptor(&header, digest, bytes.len(), snapshot_len);
    Ok(Checkpoint { bytes, descriptor })
}

pub(super) struct ParsedEnvelope<'a> {
    pub(super) header: EnvelopeMetadata,
    pub(super) payload: &'a [u8],
    pub(super) snapshot_len: usize,
    pub(super) digest: CheckpointDigest,
}

pub(super) fn parse_envelope<'a>(bytes: &'a [u8], limits: &Limits) -> Result<ParsedEnvelope<'a>> {
    check_limit(bytes.len(), limits.max_envelope_bytes, "envelope")?;
    if bytes.len() < PREFIX_LEN + DIGEST_LEN || &bytes[..8] != MAGIC {
        return Err(Error::new(
            ErrorKind::InvalidEnvelope,
            "missing checkpoint header",
        ));
    }
    let version = u16::from_le_bytes(bytes[8..10].try_into().unwrap());
    if version != 1 && version != VERSION {
        return Err(Error::new(
            ErrorKind::UnsupportedVersion,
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
        return Err(Error::new(ErrorKind::InvalidEnvelope, "snapshot is empty"));
    }
    let payload_start = PREFIX_LEN
        .checked_add(metadata_len)
        .ok_or_else(|| limit_error("metadata size overflow"))?;
    let digest_start = payload_start
        .checked_add(payload_len)
        .ok_or_else(|| limit_error("payload size overflow"))?;
    if digest_start.checked_add(DIGEST_LEN) != Some(bytes.len()) {
        return Err(Error::new(
            ErrorKind::InvalidEnvelope,
            "truncated envelope or trailing bytes",
        ));
    }
    let digest: CheckpointDigest = bytes[digest_start..].try_into().unwrap();
    if hash(&bytes[..digest_start]) != digest {
        return Err(Error::new(
            ErrorKind::Integrity,
            "envelope checksum differs",
        ));
    }
    let wire: EnvelopeMetadataWire<'_> = serde_json::from_slice(&bytes[PREFIX_LEN..payload_start])
        .map_err(|e| Error::new(ErrorKind::InvalidEnvelope, e.to_string()))?;
    let continuation = wire
        .continuation
        .map(|raw| {
            let mut deserializer = serde_json::Deserializer::from_str(raw.get());
            let continuation = crate::CheckpointContinuation::deserialize_with_limits(
                &mut deserializer,
                limits.continuation,
            )?;
            deserializer.end()?;
            Ok::<_, serde_json::Error>(continuation)
        })
        .transpose()
        .map_err(|e| Error::new(ErrorKind::InvalidEnvelope, e.to_string()))?;
    let header = EnvelopeMetadata {
        native: wire.native,
        session: wire.session,
        compression: wire.compression,
        encoding: wire.encoding,
        depth: wire.depth,
        snapshot_digest: wire.snapshot_digest,
        continuation,
    };
    Ok(ParsedEnvelope {
        header,
        payload: &bytes[payload_start..digest_start],
        snapshot_len,
        digest,
    })
}

/// Borrow continuation JSON so its byte arrays obey the reader's limits during decoding.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvelopeMetadataWire<'a> {
    native: super::SnapshotNativeCompatibility,
    session: super::Metadata,
    compression: Compression,
    encoding: CheckpointEncoding,
    depth: u32,
    snapshot_digest: CheckpointDigest,
    #[serde(default, borrow)]
    continuation: Option<&'a serde_json::value::RawValue>,
}

pub(super) fn descriptor(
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

fn compression_error(error: std::io::Error) -> Error {
    let kind = if error.kind() == std::io::ErrorKind::OutOfMemory {
        ErrorKind::LimitExceeded
    } else {
        ErrorKind::Compression
    };
    Error::new(kind, error.to_string())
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
                "checkpoint exceeds configured byte limit",
            ));
        }
        self.bytes
            .try_reserve(bytes.len())
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::OutOfMemory, error))?;
        self.bytes.extend_from_slice(bytes);
        self.remaining -= bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
