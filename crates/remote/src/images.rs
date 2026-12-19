use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

mod patches;
mod wire;
pub(crate) use wire::{receive_batch, send};

pub(crate) const OPERATION: &str = "session_images";
pub(crate) const MAX_RECORDS: usize = 1024;
pub(crate) const MAX_TRANSFERS: usize = 1024;
pub(crate) const MAX_BYTES: usize = 64 * 1024 * 1024;
pub(crate) type Id = [u8; 32];

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Opening {
    Images {
        session_images: Plan,
    },
    #[cfg(feature = "blobs")]
    Blobs {
        artifact_blobs: crate::blobs::Transfer,
    },
    Command(crate::Request),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub since: crate::Cursor,
    pub next: crate::Cursor,
    pub known: BTreeSet<Id>,
}

impl Plan {
    pub fn validate(&self) -> Result<()> {
        if self.since.session != self.next.session
            || self.since.is_projected()
            || self.next.is_projected()
            || self
                .next
                .sequence
                .checked_sub(self.since.sequence)
                .is_none_or(|count| count > MAX_RECORDS as u64)
            || self.known.len() > MAX_TRANSFERS
        {
            return Err(invalid("invalid image transfer plan"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Transfer {
    pub offset: usize,
    pub id: Id,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub sequence: u64,
    pub transfers: Vec<Transfer>,
}

#[derive(Clone, Default)]
pub(crate) struct Batch {
    pub records: Vec<Record>,
    pub blobs: BTreeMap<Id, Arc<[u8]>>,
    pub bases: BTreeMap<Id, Arc<[u8]>>,
}

#[derive(Clone, Default)]
pub(crate) struct Cache {
    blobs: BTreeMap<Id, Arc<[u8]>>,
    oldest: VecDeque<Id>,
    bytes: usize,
}

impl Cache {
    pub fn ids(&self) -> BTreeSet<Id> {
        // Leave room for the rest of the opening within its 128 KiB JSON frame.
        self.oldest.iter().rev().take(512).copied().collect()
    }

    pub fn get(&self, id: &Id) -> Option<&[u8]> {
        self.blobs.get(id).map(AsRef::as_ref)
    }

    pub fn complete(&self, batch: &mut Batch, known: &BTreeSet<Id>) -> Result<()> {
        for id in references(&batch.records)? {
            if let std::collections::btree_map::Entry::Vacant(entry) = batch.blobs.entry(id) {
                let blob = self
                    .blobs
                    .get(&id)
                    .ok_or_else(|| invalid("missing image content"))?;
                entry.insert(Arc::clone(blob));
            }
        }
        batch.bases = known
            .iter()
            .filter_map(|id| self.blobs.get(id).map(|blob| (*id, Arc::clone(blob))))
            .collect();
        Ok(())
    }

    pub fn insert_batch(&mut self, batch: &Batch) -> Result<Vec<Record>> {
        let required = validate_batch(batch)?;
        let mut bytes = 0;
        for id in &required {
            let blob = batch
                .blobs
                .get(id)
                .or_else(|| self.blobs.get(id))
                .ok_or_else(|| invalid("missing image content"))?;
            bytes += blob.len();
            if bytes > MAX_BYTES {
                return Err(invalid("image batch exceeds the decoded size limit"));
            }
        }

        // Keep every current reference, even when it predates a newly received blob.
        let added_bytes: usize = batch
            .blobs
            .iter()
            .filter(|(id, _)| !self.blobs.contains_key(*id))
            .map(|(_, blob)| blob.len())
            .sum();
        let added_entries = batch
            .blobs
            .keys()
            .filter(|id| !self.blobs.contains_key(*id))
            .count();
        while self.bytes + added_bytes > MAX_BYTES
            || self.blobs.len() + added_entries > MAX_TRANSFERS
        {
            let id = self
                .oldest
                .pop_front()
                .expect("cache contains eviction candidates");
            if required.contains(&id) {
                self.oldest.push_back(id);
            } else if let Some(blob) = self.blobs.remove(&id) {
                self.bytes -= blob.len();
            }
        }
        for (id, blob) in &batch.blobs {
            if !self.blobs.contains_key(id) {
                self.bytes += blob.len();
                self.blobs.insert(*id, Arc::clone(blob));
                self.oldest.push_back(*id);
            }
        }
        Ok(batch.records.clone())
    }
}

fn references(records: &[Record]) -> Result<BTreeSet<Id>> {
    if records.len() > MAX_RECORDS {
        return Err(invalid("too many image records"));
    }
    let mut count = 0;
    let mut ids = BTreeSet::new();
    for record in records {
        count += record.transfers.len();
        if count > MAX_TRANSFERS {
            return Err(invalid("too many image transfers"));
        }
        for transfer in &record.transfers {
            ids.insert(transfer.id);
        }
    }
    Ok(ids)
}

fn validate_batch(batch: &Batch) -> Result<BTreeSet<Id>> {
    let required = references(&batch.records)?;
    if batch.bases.len() > MAX_TRANSFERS {
        return Err(invalid("too many image patch bases"));
    }
    let mut base_bytes = 0usize;
    for (id, blob) in &batch.bases {
        base_bytes = base_bytes
            .checked_add(blob.len())
            .ok_or_else(|| invalid("image bases exceed the size limit"))?;
        if base_bytes > MAX_BYTES || blake3::hash(blob).as_bytes() != id {
            return Err(invalid("invalid image patch base"));
        }
    }
    let mut bytes = 0;
    for (id, blob) in &batch.blobs {
        if !required.contains(id) {
            return Err(invalid("unreferenced image content"));
        }
        bytes += blob.len();
        if bytes > MAX_BYTES {
            return Err(invalid("image batch exceeds the decoded size limit"));
        }
        if blake3::hash(blob).as_bytes() != id {
            return Err(invalid("image content hash mismatch"));
        }
    }
    Ok(required)
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

#[cfg(test)]
mod tests;
