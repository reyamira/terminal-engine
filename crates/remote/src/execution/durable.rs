//! Private redb journal. Reservations commit before workers can execute a command.
use super::*;
use redb::{Database, ReadableTable, TableDefinition, TableHandle, backends::FileBackend};
use std::{
    fs::File,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const PEERS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("execution-peers-v1");
const TASKS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("execution-tasks-v1");
const ARTIFACTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("execution-artifacts-v1");

#[cfg(test)]
#[path = "../storage_fault.rs"]
mod fault;

pub(super) struct Journal(
    Database,
    #[cfg(test)] std::sync::Arc<std::sync::atomic::AtomicBool>,
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub owner: EndpointId,
    pub command: Command,
    pub task: Task,
    pub result: Option<TaskResult>,
}

#[derive(Serialize)]
struct RecordRef<'a> {
    owner: EndpointId,
    command: &'a Command,
    task: &'a Task,
    result: Option<&'a TaskResult>,
}

type RecoveredTask = (Record, Vec<(Artifact, Vec<u8>)>);
pub(super) struct Recovery {
    pub peers: Vec<(EndpointId, u64)>,
    pub tasks: Vec<RecoveredTask>,
}

impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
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
            return Err(invalid(
                "execution journal must be a private regular file without hard links",
            ));
        }
        let backend = FileBackend::new(file);
        #[cfg(test)]
        let failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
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
                name if name == PEERS.name() => 1,
                name if name == TASKS.name() => 2,
                name if name == ARTIFACTS.name() => 4,
                _ => return Err(storage("unsupported execution journal schema")),
            };
        }
        if !matches!(tables, 0 | 7)
            || txn
                .list_multimap_tables()
                .map_err(storage)?
                .next()
                .is_some()
        {
            return Err(storage(
                "incomplete or unsupported execution journal schema",
            ));
        }
        {
            txn.open_table(PEERS).map_err(storage)?;
            txn.open_table(TASKS).map_err(storage)?;
            txn.open_table(ARTIFACTS).map_err(storage)?;
        }
        txn.commit().map_err(storage)?;
        directory.sync_all()?;
        Ok(Self(
            db,
            #[cfg(test)]
            failed,
        ))
    }

    #[cfg(test)]
    pub fn fail_writes(&self) {
        self.1.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Recovery never queues commands. A reservation without a terminal result
    /// cannot prove whether a child ran, so it becomes an interrupted result.
    pub fn recover(&self, limits: &Limits) -> Result<Recovery> {
        use redb::ReadableTableMetadata;
        let txn = self.0.begin_write().map_err(storage)?;
        let peers = {
            let table = txn.open_table(PEERS).map_err(storage)?;
            if table.len().map_err(storage)? > limits.principals as u64 {
                return Err(storage("principal bound exceeded"));
            }
            let mut peers = Vec::new();
            for row in table.iter().map_err(storage)? {
                let (key, value) = row.map_err(storage)?;
                let (peer, sequence): (EndpointId, u64) =
                    serde_json::from_slice(value.value()).map_err(storage)?;
                if key.value() != peer.as_bytes() {
                    return Err(storage("principal identity mismatch"));
                }
                peers.push((peer, sequence));
            }
            peers
        };
        let mut records = {
            let table = txn.open_table(TASKS).map_err(storage)?;
            // Bound decode admission separately from the retained history selection.
            if table.len().map_err(storage)? > limits.recovery_tasks() as u64 {
                return Err(storage("task bound exceeded"));
            }
            let mut records = Vec::new();
            let mut sequences = std::collections::HashSet::new();
            for row in table.iter().map_err(storage)? {
                let (key, value) = row.map_err(storage)?;
                if value.value().len() > crate::MAX_FRAME + REQUEST_FRAME + 4096 {
                    return Err(storage("task record exceeds the wire-derived byte bound"));
                }
                let mut record: Record = serde_json::from_slice(value.value()).map_err(storage)?;
                if key.value() != record.command.id.as_bytes()
                    || record.task.id != record.command.id
                    || record.task.sequence != record.command.sequence
                    || record.command.sequence == 0
                    || record.task.operation != record.command.operation
                    || !peers.iter().any(|(peer, sequence)| {
                        *peer == record.owner && *sequence >= record.command.sequence
                    })
                    || record.task.status.finished() != record.result.is_some()
                    || record.task.status.finished() != record.task.finished_unix_ms.is_some()
                    || record
                        .result
                        .as_ref()
                        .is_some_and(|result| result.status != record.task.status)
                    || !sequences.insert((record.owner, record.command.sequence))
                {
                    return Err(storage("task identity or reservation mismatch"));
                }
                let interrupted = !record.task.status.finished();
                if interrupted {
                    record.task.status = Status::Interrupted;
                    record.task.finished_unix_ms = Some(now_ms());
                    let mut result = service::empty_result(Status::Interrupted);
                    result.errors.push(
                        "supervisor restarted without durable completion; side effects may have occurred".into(),
                    );
                    record.result = Some(result);
                }
                records.push((record, interrupted));
            }
            records
        };
        records.sort_by_key(|(record, _)| {
            (
                record.task.finished_unix_ms,
                record.task.submitted_unix_ms,
                record.task.id,
            )
        });
        let mut retained = Vec::new();
        let mut bytes = 0usize;
        let mut evicted = Vec::new();
        // Select newest records before allocating artifact payloads.
        for (record, interrupted) in records.into_iter().rev() {
            let result = record.result.as_ref().unwrap();
            let size = payload_bytes(result)?;
            if retained.len() >= limits.history || size > limits.history_bytes.saturating_sub(bytes)
            {
                evicted.push(record.task.id);
            } else {
                bytes += size;
                retained.push((record, interrupted));
            }
        }
        retained.reverse();
        let mut tasks = Vec::with_capacity(retained.len());
        let mut interrupted_indices = Vec::new();
        {
            let table = txn.open_table(ARTIFACTS).map_err(storage)?;
            for (record, interrupted) in retained {
                if interrupted {
                    interrupted_indices.push(tasks.len());
                }
                let mut artifacts = Vec::new();
                for (index, artifact) in
                    record.result.as_ref().unwrap().artifacts.iter().enumerate()
                {
                    let key = artifact_key(record.task.id, index);
                    let data = table
                        .get(key.as_slice())
                        .map_err(storage)?
                        .ok_or_else(|| storage("retained artifact is missing"))?;
                    let data = data.value();
                    if data.len() as u64 != artifact.size
                        || crate::artifact::digest(data) != artifact.digest
                    {
                        return Err(storage("retained artifact integrity mismatch"));
                    }
                    artifacts.push((artifact.clone(), data.to_vec()));
                }
                tasks.push((record, artifacts));
            }
        }
        if !evicted.is_empty() || !interrupted_indices.is_empty() {
            let mut table = txn.open_table(TASKS).map_err(storage)?;
            let mut artifacts = txn.open_table(ARTIFACTS).map_err(storage)?;
            for id in evicted {
                remove(&mut table, &mut artifacts, id)?;
            }
            for index in interrupted_indices {
                let (record, _) = &tasks[index];
                let bytes = encode(
                    record.owner,
                    &record.command,
                    &record.task,
                    record.result.as_ref(),
                )?;
                table
                    .insert(record.task.id.as_bytes().as_slice(), bytes.as_slice())
                    .map_err(storage)?;
            }
            drop(artifacts);
            drop(table);
            txn.commit().map_err(storage)?;
        }
        Ok(Recovery { peers, tasks })
    }

    pub fn reserve(&self, owner: EndpointId, command: &Command, task: &Task) -> Result<()> {
        let bytes = encode(owner, command, task, None)?;
        let peer = serde_json::to_vec(&(owner, command.sequence)).map_err(storage)?;
        let txn = self.0.begin_write().map_err(storage)?;
        {
            txn.open_table(PEERS)
                .map_err(storage)?
                .insert(owner.as_bytes().as_slice(), peer.as_slice())
                .map_err(storage)?;
            txn.open_table(TASKS)
                .map_err(storage)?
                .insert(command.id.as_bytes().as_slice(), bytes.as_slice())
                .map_err(storage)?;
        }
        txn.commit().map_err(storage)
    }

    pub fn finish(
        &self,
        owner: EndpointId,
        command: &Command,
        task: &Task,
        result: &TaskResult,
        artifacts: &[(Artifact, Vec<u8>)],
        evicted: &[Uuid],
    ) -> Result<()> {
        let bytes = encode(owner, command, task, Some(result))?;
        let txn = self.0.begin_write().map_err(storage)?;
        {
            let mut table = txn.open_table(TASKS).map_err(storage)?;
            let mut payloads = txn.open_table(ARTIFACTS).map_err(storage)?;
            if !evicted.contains(&task.id) {
                table
                    .insert(task.id.as_bytes().as_slice(), bytes.as_slice())
                    .map_err(storage)?;
                for (index, (_, data)) in artifacts.iter().enumerate() {
                    payloads
                        .insert(artifact_key(task.id, index).as_slice(), data.as_slice())
                        .map_err(storage)?;
                }
            }
            for id in evicted {
                remove(&mut table, &mut payloads, *id)?;
            }
        }
        txn.commit().map_err(storage)
    }
}

fn payload_bytes(result: &TaskResult) -> Result<usize> {
    if result.artifacts.len() > 8 || result.artifacts.iter().any(|a| a.size > MAX_ARTIFACT_SIZE) {
        return Err(storage("artifact bound exceeded"));
    }
    result.artifacts.iter().try_fold(
        result
            .stdout
            .bytes
            .len()
            .checked_add(result.stderr.bytes.len())
            .ok_or_else(|| storage("result size overflow"))?,
        |bytes, artifact| {
            bytes
                .checked_add(artifact.size as usize)
                .ok_or_else(|| storage("artifact size overflow"))
        },
    )
}

fn encode(
    owner: EndpointId,
    command: &Command,
    task: &Task,
    result: Option<&TaskResult>,
) -> Result<Vec<u8>> {
    serde_json::to_vec(&RecordRef {
        owner,
        command,
        task,
        result,
    })
    .map_err(storage)
}

fn artifact_key(id: Uuid, index: usize) -> [u8; 17] {
    let mut key = [0; 17];
    key[..16].copy_from_slice(id.as_bytes());
    key[16] = index as u8;
    key
}

fn remove(
    tasks: &mut redb::Table<&[u8], &[u8]>,
    artifacts: &mut redb::Table<&[u8], &[u8]>,
    id: Uuid,
) -> Result<()> {
    tasks.remove(id.as_bytes().as_slice()).map_err(storage)?;
    for index in 0..8 {
        artifacts
            .remove(artifact_key(id, index).as_slice())
            .map_err(storage)?;
    }
    Ok(())
}

fn storage(error: impl std::fmt::Display) -> Error {
    Error::Uncertain(format!("execution journal: {error}"))
}

#[cfg(test)]
mod tests;
