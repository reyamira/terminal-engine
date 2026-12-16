//! Optional Iroh Blobs wire format inside the authenticated terminal protocol.
//!
//! Each existing cache range is a blob; a request-local hash sequence pipelines
//! only the missing ranges. Hashes never grant access to the host's private cache.
use crate::{
    CHUNK, Error, Request, Result, SessionId,
    artifact::{Id, MAX_SIZE},
};
use serde::{Deserialize, Serialize};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

mod client;
mod transfer;
pub(crate) use transfer::send;

pub(crate) const TRANSFERS: usize = 4;
pub(crate) const DEADLINE: Duration = Duration::from_secs(120);
// Payload admitted on one authenticated connection, including failed attempts.
const QUOTA: u64 = 4 * MAX_SIZE;

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Opening {
    Blobs { artifact_blobs: Transfer },
    Command(Request),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Transfer {
    pub session: SessionId,
    pub id: Id,
    pub size: u64,
    pub ranges: Vec<Wanted>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Wanted {
    pub offset: u64,
    #[serde(with = "hash_bytes")]
    pub hash: Id,
}

impl Transfer {
    pub fn validate(&self) -> Result<()> {
        if self.size == 0
            || self.size > MAX_SIZE
            || self.ranges.is_empty()
            || self.ranges.len() as u64 > self.size.div_ceil(CHUNK as u64)
        {
            return Err(invalid("invalid blob transfer bounds"));
        }
        let mut previous = None;
        for range in &self.ranges {
            if range.offset >= self.size
                || range.offset % CHUNK as u64 != 0
                || previous.is_some_and(|offset| range.offset <= offset)
            {
                return Err(invalid("blob ranges must be aligned, unique, and ordered"));
            }
            previous = Some(range.offset);
        }
        Ok(())
    }

    pub fn length(&self, offset: u64) -> usize {
        (self.size - offset).min(CHUNK as u64) as usize
    }

    pub fn bytes(&self) -> u64 {
        self.ranges
            .iter()
            .map(|range| self.length(range.offset) as u64)
            .sum()
    }

    pub fn hashes(&self) -> Vec<u8> {
        let mut hashes = Vec::with_capacity(self.ranges.len() * 32);
        for range in &self.ranges {
            hashes.extend_from_slice(&range.hash.0);
        }
        hashes
    }
}

pub(crate) fn reserve(used: &AtomicU64, bytes: u64) -> Result<()> {
    used.try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
        used.checked_add(bytes).filter(|total| *total <= QUOTA)
    })
    .map(|_| ())
    .map_err(|_| Error::Busy)
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

// Base64 keeps the largest resume plan below the existing 128KiB request frame.
mod hash_bytes {
    use super::Id;
    use serde::{Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(id: &Id, serializer: S) -> Result<S::Ok, S::Error> {
        crate::protocol::binary::serialize(&id.0, serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Id, D::Error> {
        let bytes = crate::protocol::binary::deserialize(deserializer)?;
        bytes
            .try_into()
            .map(Id)
            .map_err(|_| D::Error::custom("invalid blob hash length"))
    }
}

#[cfg(test)]
mod tests;
