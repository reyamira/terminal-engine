use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

mod delivery;
pub(crate) use delivery::Delivery;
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

/// Content whose hash was checked before it entered the local resource graph.
/// Keep the bytes private so clones cannot invalidate that check.
#[derive(Clone, Debug)]
pub(crate) struct Resource {
    id: Id,
    bytes: Arc<[u8]>,
}

impl Resource {
    pub fn new(bytes: Arc<[u8]>) -> Self {
        Self {
            id: *blake3::hash(&bytes).as_bytes(),
            bytes,
        }
    }

    pub fn verify(id: Id, bytes: Arc<[u8]>) -> Result<Self> {
        let resource = Self::new(bytes);
        if resource.id != id {
            return Err(invalid("image content hash mismatch"));
        }
        Ok(resource)
    }

    pub fn intern(bytes: Vec<u8>, lookup: impl FnOnce(&Id) -> Option<Self>) -> Self {
        let id = *blake3::hash(&bytes).as_bytes();
        lookup(&id)
            .filter(|resource| resource.id == id)
            .unwrap_or_else(|| Self {
                id,
                bytes: Arc::from(bytes),
            })
    }

    pub fn id(&self) -> Id {
        self.id
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }
}

impl AsRef<[u8]> for Resource {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl std::ops::Deref for Resource {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

#[derive(Clone, Default)]
pub(crate) struct Batch {
    pub records: Vec<Record>,
    pub blobs: BTreeMap<Id, Resource>,
    pub bases: BTreeMap<Id, Resource>,
    pub base_order: Vec<Id>,
}

impl Batch {
    pub fn candidates<'a>(
        &'a self,
        known: &'a BTreeSet<Id>,
    ) -> impl Iterator<Item = (&'a Id, &'a [u8])> {
        // Explicit cache/journal recency wins. Record order also gives manually
        // assembled batches a meaningful order before the unordered fallback.
        self.base_order
            .iter()
            .chain(
                self.records
                    .iter()
                    .rev()
                    .flat_map(|record| record.transfers.iter().rev().map(|transfer| &transfer.id)),
            )
            .chain(self.bases.keys().rev())
            .chain(self.blobs.keys().rev())
            .filter(|id| known.contains(*id))
            .filter_map(|id| {
                self.bases
                    .get(id)
                    .or_else(|| self.blobs.get(id))
                    .map(|resource| (id, resource.as_slice()))
            })
    }
}

#[derive(Clone, Default)]
pub(crate) struct Cache {
    blobs: BTreeMap<Id, Resource>,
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
        for id in validate_batch(batch)? {
            if let std::collections::btree_map::Entry::Vacant(entry) = batch.blobs.entry(id) {
                let blob = self
                    .blobs
                    .get(&id)
                    .ok_or_else(|| invalid("missing image content"))?;
                entry.insert(blob.clone());
            }
        }
        batch.bases = known
            .iter()
            .filter_map(|id| self.blobs.get(id).map(|blob| (*id, blob.clone())))
            .collect();
        batch.base_order = self
            .oldest
            .iter()
            .rev()
            .filter(|id| known.contains(*id))
            .copied()
            .collect();
        Ok(())
    }

    pub fn insert_batch(&mut self, batch: &Batch) -> Result<Vec<Record>> {
        let mut required = validate_batch(batch)?;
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
                self.blobs.insert(*id, blob.clone());
            }
        }
        // A repeated reference is recent even when the peer sends no bytes.
        self.oldest.retain(|id| !required.contains(id));
        let mut recent = Vec::with_capacity(required.len());
        for transfer in batch
            .records
            .iter()
            .rev()
            .flat_map(|record| record.transfers.iter().rev())
        {
            if required.remove(&transfer.id) {
                recent.push(transfer.id);
            }
        }
        self.oldest.extend(recent.into_iter().rev());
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
        if base_bytes > MAX_BYTES || blob.id != *id {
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
        if blob.id != *id {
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
