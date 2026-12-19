use super::{Exchange, FORMAT_VERSION};
use crate::Result;
use sha2::{Digest, Sha256};
use std::io::{self, Write};

const MAGIC: &[u8; 8] = b"TESESS\0\n";
const HEADER_BYTES: usize = 8 + 4 + 8 + 32;

// The digest covers exact payload bytes. No JSON canonicalization is required.
// The fixed header is magic, little-endian version, little-endian payload length,
// SHA-256 payload digest, then UTF-8 JSON. No compression or external references.
pub(super) fn encode(exchange: &Exchange, max_bytes: usize) -> Result<Vec<u8>> {
    if max_bytes < HEADER_BYTES {
        return Err(crate::Error::invalid(
            "exchange byte limit is smaller than header",
        ));
    }
    let mut bytes = vec![0; HEADER_BYTES];
    serde_json::to_writer(
        BoundedWriter {
            bytes: &mut bytes,
            max_bytes,
        },
        exchange,
    )?;
    let length = u64::try_from(bytes.len() - HEADER_BYTES)
        .map_err(|_| crate::Error::invalid("exchange payload length overflow"))?;
    let digest = Sha256::digest(&bytes[HEADER_BYTES..]);
    bytes[..8].copy_from_slice(MAGIC);
    // Preserve v1 interoperability when no output needs the new event type.
    let version = if exchange
        .recording
        .as_ref()
        .is_some_and(super::Recording::has_images)
    {
        FORMAT_VERSION
    } else {
        1
    };
    bytes[8..12].copy_from_slice(&version.to_le_bytes());
    bytes[12..20].copy_from_slice(&length.to_le_bytes());
    bytes[20..HEADER_BYTES].copy_from_slice(&digest);
    Ok(bytes)
}

pub(super) fn decode(bytes: &[u8], max_bytes: usize) -> Result<Exchange> {
    if bytes.len() > max_bytes {
        return Err(crate::Error::data("exchange byte limit exceeded"));
    }
    if bytes.len() < HEADER_BYTES || &bytes[..8] != MAGIC {
        return Err(crate::Error::data("invalid exchange header"));
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    if !(1..=FORMAT_VERSION).contains(&version) {
        return Err(crate::Error::data("unsupported exchange version"));
    }
    let length = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
    if u64::try_from(bytes.len() - HEADER_BYTES).ok() != Some(length) {
        return Err(crate::Error::data("exchange payload length mismatch"));
    }
    let payload = &bytes[HEADER_BYTES..];
    if Sha256::digest(payload).as_slice() != &bytes[20..HEADER_BYTES] {
        return Err(crate::Error::data("exchange integrity check failed"));
    }
    let exchange: Exchange = serde_json::from_slice(payload)?;
    if version == 1
        && exchange
            .recording
            .as_ref()
            .is_some_and(super::Recording::has_images)
    {
        return Err(crate::Error::data(
            "image transfers require exchange version 2",
        ));
    }
    Ok(exchange)
}

struct BoundedWriter<'a> {
    bytes: &'a mut Vec<u8>,
    max_bytes: usize,
}

impl Write for BoundedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.max_bytes.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other("exchange byte limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
