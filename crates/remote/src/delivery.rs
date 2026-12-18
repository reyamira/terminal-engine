//! Private, bounded delivery evidence. This journal never stores input or key text.
//!
//! A pending reservation is committed before the host can submit input. A crash can
//! leave that reservation uncertain; it never authorizes replay. Accepted and
//! delivered evidence describe a historical PTY, not command execution. Missing or
//! expired evidence does not prove that input was lost.
//!
//! Open and query stores outside the session owner thread. Hosts use a bounded
//! worker for all journal operations. Retain a cloned `Store` to inspect evidence
//! after host shutdown or reopen the same file after restart.
use crate::{Cursor, EndpointId, Error, Result, SessionId, Uuid};
use redb::{
    Database, ReadableDatabase, ReadableTable, TableDefinition, TableHandle, backends::FileBackend,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    num::NonZeroUsize,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use terminal_engine::{InputDelivery, InputDeliveryState, InputReceipt};

const RECORDS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("delivery-evidence-v1");
const ORDER: TableDefinition<&[u8], &[u8]> = TableDefinition::new("delivery-order-v1");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("delivery-metadata-v1");
const RECOVERY: TableDefinition<&[u8], &[u8]> = TableDefinition::new("delivery-recovery-v1");
const RECOVERY_ORDER: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("delivery-recovery-order-v1");
const MAX_RECORDS: usize = 65_536;

#[cfg(test)]
#[path = "storage_fault.rs"]
mod fault;

/// Retention limits apply to metadata only. Expiry removes duplicate evidence too.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub max_records: NonZeroUsize,
    pub max_age: Duration,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            max_records: NonZeroUsize::new(4096).unwrap(),
            max_age: Duration::from_secs(7 * 24 * 60 * 60),
        }
    }
}

/// Last observed recovery point. References do not retain checkpoint contents.
/// A checkpoint can expire from the host's artifact cache independently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recovery {
    pub cursor: Cursor,
    pub share_generation: Uuid,
    pub checkpoint: Option<CheckpointRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointRef {
    pub cursor: Cursor,
    pub id: crate::artifact::Id,
}

/// Delivery is an OS byte boundary, never an acknowledgement from the program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum State {
    /// Reserved durably; admission may or may not have happened before a crash.
    Pending,
    /// Admission failed or could not be observed. Never resend automatically.
    Uncertain,
    Accepted {
        receipt: InputReceipt,
        delivery: InputDelivery,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Pending,
    Uncertain,
    Accepted,
    Delivered,
    Closed,
}
impl State {
    pub fn stage(&self) -> Stage {
        match self {
            Self::Pending => Stage::Pending,
            Self::Uncertain => Stage::Uncertain,
            Self::Accepted { delivery, .. } => match delivery.state {
                InputDeliveryState::Pending => Stage::Accepted,
                InputDeliveryState::Delivered => Stage::Delivered,
                InputDeliveryState::Closed => Stage::Closed,
            },
        }
    }
}

/// Historical evidence, scoped to a cryptographic peer, process, and session.
/// `share_generation` distinguishes revocation/re-sharing of the same live PTY.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub peer: EndpointId,
    pub id: Uuid,
    pub process_generation: Uuid,
    pub session: SessionId,
    pub share_generation: Uuid,
    pub created_at_millis: u64,
    pub state: State,
    pub recovery: Option<Recovery>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub evidence: Evidence,
    pub fingerprint: [u8; 32],
}

impl Record {
    fn decode(stored_key: &[u8], bytes: &[u8]) -> Result<Self> {
        let record: Self = serde_json::from_slice(bytes).map_err(storage)?;
        let evidence = &record.evidence;
        if stored_key != key(evidence.peer, evidence.id) {
            return Err(storage("evidence identity mismatch"));
        }
        if let State::Accepted { receipt, delivery } = &evidence.state
            && (receipt.session_id != evidence.session
                || receipt.end.checked_sub(receipt.start) != Some(delivery.accepted_bytes)
                || delivery.delivered_bytes > delivery.accepted_bytes
                || (delivery.state == InputDeliveryState::Delivered
                    && delivery.delivered_bytes != delivery.accepted_bytes))
        {
            return Err(storage("delivery receipt mismatch"));
        }
        if let Some(recovery) = &evidence.recovery {
            validate_recovery(recovery, evidence.session, evidence.share_generation)?;
        }
        Ok(record)
    }
}

fn validate_recovery(recovery: &Recovery, session: SessionId, generation: Uuid) -> Result<()> {
    if recovery.cursor.session != session
        || recovery.share_generation != generation
        || recovery.checkpoint.as_ref().is_some_and(|checkpoint| {
            checkpoint.cursor.session != session
                || checkpoint.cursor.sequence > recovery.cursor.sequence
        })
    {
        return Err(storage("recovery identity or cursor mismatch"));
    }
    Ok(())
}

/// Cloneable owner-side handle. Blocking methods must not run on a parser thread.
#[derive(Clone)]
pub struct Store {
    db: Arc<Database>,
    options: Options,
    work: Arc<(std::sync::Mutex<Work>, std::sync::Condvar)>,
    #[cfg(test)]
    failed: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Default)]
struct Work {
    pending: usize,
    failure: Option<String>,
    active: std::collections::HashMap<[u8; 48], usize>,
}

pub(crate) struct Reservation {
    store: Store,
    key: [u8; 48],
}
impl Drop for Reservation {
    fn drop(&mut self) {
        let mut work = self.store.work.0.lock().unwrap();
        let count = work.active.get_mut(&self.key).unwrap();
        *count -= 1;
        if *count == 0 {
            work.active.remove(&self.key);
        }
    }
}

impl Store {
    /// Open a private regular file without following symlinks or accepting hard links.
    /// The parent directory must exist. Redb commits use immediate durability.
    pub fn open(path: impl AsRef<Path>, options: Options) -> Result<Self> {
        if options.max_records.get() > MAX_RECORDS || options.max_age.as_millis() == 0 {
            return Err(Error::Invalid("invalid delivery retention limits".into()));
        }
        let path = path.as_ref();
        let directory = File::open(
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.mode() & 0o077 != 0 || metadata.nlink() != 1 {
            return Err(Error::Invalid(
                "delivery store must be a private regular file without hard links".into(),
            ));
        }
        let backend = FileBackend::new(file);
        #[cfg(test)]
        let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(test)]
        let backend = fault::Backend::new(backend, failed.clone());
        let db = Database::builder()
            .set_cache_size(2 * 1024 * 1024)
            .create_with_backend(backend)
            .map_err(storage)?;
        let txn = db.begin_write().map_err(storage)?;
        let mut tables = 0;
        for table in txn.list_tables().map_err(storage)? {
            tables |= match table.name() {
                name if name == RECORDS.name() => 1,
                name if name == ORDER.name() => 2,
                name if name == META.name() => 4,
                name if name == RECOVERY.name() => 8,
                name if name == RECOVERY_ORDER.name() => 16,
                _ => return Err(storage("unsupported delivery journal schema")),
            };
        }
        // Recovery references were added to the original evidence/index pair.
        if (tables != 0 && tables & 3 != 3)
            || !matches!(tables & 24, 0 | 24)
            || txn
                .list_multimap_tables()
                .map_err(storage)?
                .next()
                .is_some()
        {
            return Err(storage("incomplete or unsupported delivery journal schema"));
        }
        {
            // Old stores remain readable, but new fingerprints use an owner-local
            // secret. Never write that secret alongside low-entropy key evidence.
            txn.open_table(META)
                .map_err(storage)?
                .remove("fingerprint-key")
                .map_err(storage)?;
            txn.open_table(RECORDS).map_err(storage)?;
            txn.open_table(ORDER).map_err(storage)?;
            txn.open_table(RECOVERY).map_err(storage)?;
            txn.open_table(RECOVERY_ORDER).map_err(storage)?;
        }
        txn.commit().map_err(storage)?;
        // Durable rows also need a durable filename when this open creates the file.
        directory.sync_all()?;
        let store = Self {
            db: Arc::new(db),
            options,
            work: Arc::new(Default::default()),
            #[cfg(test)]
            failed,
        };
        store.prune()?;
        Ok(store)
    }

    /// Wait for queued host writes after stopping producers. Never call on the owner.
    /// Returns a worker error instead of claiming all evidence reached disk.
    pub fn flush(&self) -> Result<()> {
        let (lock, changed) = &*self.work;
        let mut work = lock.lock().unwrap();
        while work.pending != 0 {
            work = changed.wait(work).unwrap();
        }
        match &work.failure {
            Some(error) => Err(Error::Uncertain(error.clone())),
            None => Ok(()),
        }
    }

    pub(crate) fn pin(&self, peer: EndpointId, id: Uuid) -> Reservation {
        let key = key(peer, id);
        *self.work.0.lock().unwrap().active.entry(key).or_default() += 1;
        Reservation {
            store: self.clone(),
            key,
        }
    }

    pub(crate) fn queued(&self) {
        self.work.0.lock().unwrap().pending += 1;
    }

    pub(crate) fn completed(&self, failure: Option<String>) {
        let mut work = self.work.0.lock().unwrap();
        work.pending -= 1;
        if let Some(error) = failure {
            work.failure = Some(error);
        }
        self.work.1.notify_all();
    }
    pub(crate) fn failed(&self, error: String) {
        self.work.0.lock().unwrap().failure = Some(error);
    }

    /// Retrieve retained evidence after restart. This performs blocking disk reads.
    /// Peer identity is part of the lookup; UUID knowledge is not authorization.
    pub fn get(&self, peer: EndpointId, id: Uuid) -> Result<Option<Evidence>> {
        Ok(self.record(peer, id)?.map(|record| record.evidence))
    }

    /// List retained evidence for one peer, oldest first, up to the configured bound.
    pub fn list(&self, peer: EndpointId) -> Result<Vec<Evidence>> {
        let txn = self.db.begin_read().map_err(storage)?;
        let table = txn.open_table(RECORDS).map_err(storage)?;
        let mut records = Vec::new();
        let now = now_millis();
        let first = key(peer, Uuid::from_bytes([0; 16]));
        let last = key(peer, Uuid::from_bytes([u8::MAX; 16]));
        for row in table
            .range(first.as_slice()..=last.as_slice())
            .map_err(storage)?
        {
            let (key, value) = row.map_err(storage)?;
            let mut record = Record::decode(key.value(), value.value())?;
            if record.evidence.peer == peer && !self.expired(&record.evidence, now) {
                self.recover(&txn, &mut record.evidence)?;
                records.push(record.evidence);
            }
        }
        records.sort_unstable_by_key(|record| record.created_at_millis);
        Ok(records)
    }

    pub(crate) fn record(&self, peer: EndpointId, id: Uuid) -> Result<Option<Record>> {
        let txn = self.db.begin_read().map_err(storage)?;
        let table = txn.open_table(RECORDS).map_err(storage)?;
        let mut record: Option<Record> = table
            .get(key(peer, id).as_slice())
            .map_err(storage)?
            .map(|value| Record::decode(&key(peer, id), value.value()))
            .transpose()?;
        if let Some(record) = &mut record {
            self.recover(&txn, &mut record.evidence)?;
        }
        Ok(record.filter(|record| !self.expired(&record.evidence, now_millis())))
    }

    fn recover(&self, txn: &redb::ReadTransaction, evidence: &mut Evidence) -> Result<()> {
        let table = txn.open_table(RECOVERY).map_err(storage)?;
        if let Some(value) = table
            .get(recovery_key(evidence.process_generation, evidence.share_generation).as_slice())
            .map_err(storage)?
        {
            let (updated, recovery): (u64, Recovery) =
                serde_json::from_slice(value.value()).map_err(storage)?;
            validate_recovery(&recovery, evidence.session, evidence.share_generation)?;
            if now_millis().saturating_sub(updated) < self.max_age_millis()
                && evidence
                    .recovery
                    .as_ref()
                    .is_none_or(|old| old.cursor.sequence <= recovery.cursor.sequence)
            {
                evidence.recovery = Some(recovery);
            }
        }
        Ok(())
    }

    pub(crate) fn update_recovery(&self, process: Uuid, recovery: &Recovery) -> Result<()> {
        let txn = self.db.begin_write().map_err(storage)?;
        {
            let mut table = txn.open_table(RECOVERY).map_err(storage)?;
            let mut order = txn.open_table(RECOVERY_ORDER).map_err(storage)?;
            let key = recovery_key(process, recovery.share_generation);
            let old: Option<(u64, Recovery)> = table
                .get(key.as_slice())
                .map_err(storage)?
                .map(|value| serde_json::from_slice(value.value()).map_err(storage))
                .transpose()?;
            if let Some((updated, old)) = old {
                validate_recovery(&old, recovery.cursor.session, recovery.share_generation)?;
                if old.cursor.sequence > recovery.cursor.sequence {
                    return Ok(());
                }
                order
                    .remove(recovery_order_key(updated, &key).as_slice())
                    .map_err(storage)?;
            }
            let now = now_millis();
            let bytes = serde_json::to_vec(&(now, recovery)).map_err(storage)?;
            table
                .insert(key.as_slice(), bytes.as_slice())
                .map_err(storage)?;
            order
                .insert(recovery_order_key(now, &key).as_slice(), key.as_slice())
                .map_err(storage)?;
        }
        self.trim_recovery(&txn)?;
        txn.commit().map_err(storage)
    }

    fn trim_recovery(&self, txn: &redb::WriteTransaction) -> Result<()> {
        use redb::ReadableTableMetadata;
        let mut table = txn.open_table(RECOVERY).map_err(storage)?;
        let mut order = txn.open_table(RECOVERY_ORDER).map_err(storage)?;
        let mut count = table.len().map_err(storage)? as usize;
        if order.len().map_err(storage)? as usize != count {
            return Err(Error::Uncertain("delivery recovery index mismatch".into()));
        }
        let now = now_millis();
        loop {
            let (index, key): ([u8; 40], [u8; 32]) = {
                let Some((index, key)) = order.first().map_err(storage)? else {
                    break;
                };
                (
                    index.value().try_into().map_err(storage)?,
                    key.value().try_into().map_err(storage)?,
                )
            };
            if index[8..] != key {
                return Err(storage("recovery index identity mismatch"));
            }
            let updated = u64::from_be_bytes(index[..8].try_into().unwrap());
            if count <= self.options.max_records.get()
                && now.saturating_sub(updated) < self.max_age_millis()
            {
                break;
            }
            order.remove(index.as_slice()).map_err(storage)?;
            table.remove(key.as_slice()).map_err(storage)?;
            count -= 1;
        }
        Ok(())
    }

    fn max_age_millis(&self) -> u64 {
        self.options.max_age.as_millis().min(u128::from(u64::MAX)) as u64
    }

    /// Returns existing evidence instead of granting a second admission.
    pub(crate) fn reserve(&self, record: &Record) -> Result<Option<Record>> {
        let txn = self.db.begin_write().map_err(storage)?;
        {
            let table = txn.open_table(RECORDS).map_err(storage)?;
            let existing: Option<Record> = table
                .get(key(record.evidence.peer, record.evidence.id).as_slice())
                .map_err(storage)?
                .map(|value| {
                    Record::decode(
                        &key(record.evidence.peer, record.evidence.id),
                        value.value(),
                    )
                })
                .transpose()?;
            if let Some(existing) =
                existing.filter(|record| !self.expired(&record.evidence, now_millis()))
            {
                return Ok(Some(existing));
            }
        }
        self.trim(&txn, true)?;
        {
            let mut table = txn.open_table(RECORDS).map_err(storage)?;
            let mut order = txn.open_table(ORDER).map_err(storage)?;
            let bytes = serde_json::to_vec(record).map_err(storage)?;
            table
                .insert(
                    key(record.evidence.peer, record.evidence.id).as_slice(),
                    bytes.as_slice(),
                )
                .map_err(storage)?;
            order
                .insert(
                    order_key(&record.evidence).as_slice(),
                    order_value(record).as_slice(),
                )
                .map_err(storage)?;
        }
        txn.commit().map_err(storage)?;
        Ok(None)
    }

    pub(crate) fn update(&self, record: &Record) -> Result<()> {
        let txn = self.db.begin_write().map_err(storage)?;
        {
            let mut table = txn.open_table(RECORDS).map_err(storage)?;
            let key = key(record.evidence.peer, record.evidence.id);
            let existing: Option<Record> = table
                .get(key.as_slice())
                .map_err(storage)?
                .map(|value| Record::decode(&key, value.value()))
                .transpose()?;
            // Eviction or another generation must never resurrect old evidence.
            if let Some(existing) = existing
                && existing.evidence.created_at_millis == record.evidence.created_at_millis
                && existing.evidence.process_generation == record.evidence.process_generation
                && existing.evidence.session == record.evidence.session
                && existing.evidence.share_generation == record.evidence.share_generation
                && existing.fingerprint == record.fingerprint
            {
                let bytes = serde_json::to_vec(record).map_err(storage)?;
                table
                    .insert(key.as_slice(), bytes.as_slice())
                    .map_err(storage)?;
                txn.open_table(ORDER)
                    .map_err(storage)?
                    .insert(
                        order_key(&record.evidence).as_slice(),
                        order_value(record).as_slice(),
                    )
                    .map_err(storage)?;
            }
        }
        txn.commit().map_err(storage)
    }

    pub(crate) fn cancel(&self, record: &Record) -> Result<()> {
        let txn = self.db.begin_write().map_err(storage)?;
        {
            let mut table = txn.open_table(RECORDS).map_err(storage)?;
            let key = key(record.evidence.peer, record.evidence.id);
            let existing: Option<Record> = table
                .get(key.as_slice())
                .map_err(storage)?
                .map(|value| Record::decode(&key, value.value()))
                .transpose()?;
            if existing.is_some_and(|existing| {
                existing.evidence == record.evidence
                    && existing.fingerprint == record.fingerprint
                    && matches!(existing.evidence.state, State::Pending)
            }) {
                table.remove(key.as_slice()).map_err(storage)?;
                txn.open_table(ORDER)
                    .map_err(storage)?
                    .remove(order_key(&record.evidence).as_slice())
                    .map_err(storage)?;
            }
        }
        txn.commit().map_err(storage)
    }

    fn expired(&self, evidence: &Evidence, now: u64) -> bool {
        self.expired_key(
            &key(evidence.peer, evidence.id),
            evidence.created_at_millis,
            now,
        )
    }

    fn expired_key(&self, key: &[u8; 48], created: u64, now: u64) -> bool {
        !self.work.0.lock().unwrap().active.contains_key(key)
            && now.saturating_sub(created)
                >= self.options.max_age.as_millis().min(u128::from(u64::MAX)) as u64
    }

    fn prune(&self) -> Result<()> {
        let txn = self.db.begin_write().map_err(storage)?;
        self.trim(&txn, false)?;
        self.trim_recovery(&txn)?;
        txn.commit().map_err(storage)
    }

    fn trim(&self, txn: &redb::WriteTransaction, inserting: bool) -> Result<()> {
        use redb::ReadableTableMetadata;
        let mut table = txn.open_table(RECORDS).map_err(storage)?;
        let mut order = txn.open_table(ORDER).map_err(storage)?;
        let mut count = table.len().map_err(storage)? as usize;
        if order.len().map_err(storage)? as usize != count {
            return Err(Error::Uncertain("delivery journal index mismatch".into()));
        }
        let limit = self.options.max_records.get() - usize::from(inserting);
        let now = now_millis();
        let mut removed = Vec::new();
        // Creation order makes the normal admission path one index read. Decode
        // no JSON and sort nothing while finding expired or evictable evidence.
        for row in order.iter().map_err(storage)? {
            let (index, value) = row.map_err(storage)?;
            let index: [u8; 56] = index.value().try_into().map_err(storage)?;
            let value: [u8; 49] = value.value().try_into().map_err(storage)?;
            if index[8..] != value[..48] || value[48] > 1 {
                return Err(storage("evidence index identity mismatch"));
            }
            let created = u64::from_be_bytes(index[..8].try_into().unwrap());
            let key: [u8; 48] = value[..48].try_into().unwrap();
            let expired = now.saturating_sub(created)
                >= self.options.max_age.as_millis().min(u128::from(u64::MAX)) as u64;
            if !expired && count <= limit {
                break;
            }
            if self.work.0.lock().unwrap().active.contains_key(&key) {
                continue;
            }
            if expired || (count > limit && value[48] == 0) {
                removed.push((index, key));
                count -= 1;
            }
        }
        if count > limit {
            return Err(Error::Busy);
        }
        for (index, key) in removed {
            order.remove(index.as_slice()).map_err(storage)?;
            table.remove(key.as_slice()).map_err(storage)?;
        }
        Ok(())
    }
}

fn recovery_key(process: Uuid, generation: Uuid) -> [u8; 32] {
    let mut key = [0; 32];
    key[..16].copy_from_slice(process.as_bytes());
    key[16..].copy_from_slice(generation.as_bytes());
    key
}

fn recovery_order_key(updated: u64, key: &[u8; 32]) -> [u8; 40] {
    let mut index = [0; 40];
    index[..8].copy_from_slice(&updated.to_be_bytes());
    index[8..].copy_from_slice(key);
    index
}

fn order_key(evidence: &Evidence) -> [u8; 56] {
    let mut index = [0; 56];
    index[..8].copy_from_slice(&evidence.created_at_millis.to_be_bytes());
    index[8..].copy_from_slice(&key(evidence.peer, evidence.id));
    index
}
fn order_value(record: &Record) -> [u8; 49] {
    let mut value = [0; 49];
    value[..48].copy_from_slice(&key(record.evidence.peer, record.evidence.id));
    value[48] = u8::from(matches!(
        &record.evidence.state,
        State::Pending
            | State::Accepted {
                delivery: InputDelivery {
                    state: InputDeliveryState::Pending,
                    ..
                },
                ..
            }
    ));
    value
}

pub(crate) fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}
fn key(peer: EndpointId, id: Uuid) -> [u8; 48] {
    let mut key = [0; 48];
    key[..32].copy_from_slice(peer.as_bytes());
    key[32..].copy_from_slice(id.as_bytes());
    key
}
fn storage(error: impl std::fmt::Display) -> Error {
    Error::Uncertain(format!("delivery journal: {error}"))
}

#[cfg(test)]
mod tests;
