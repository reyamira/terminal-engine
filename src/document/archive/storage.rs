use super::{ArchiveLimits, ArchivedCommand};
use crate::{Error, ErrorKind, Result};
use redb::{
    Database, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition,
    backends::FileBackend,
};
use std::{
    fs::File,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const COMMANDS: TableDefinition<u64, &[u8]> = TableDefinition::new("terminal-commands-v1");
// Last assigned cursor and total serialized payload. Always committed with the records.
const TOTALS: TableDefinition<u8, (u64, u64)> = TableDefinition::new("terminal-commands-totals-v1");
const PAGE_BYTES: usize = 8 << 20;

pub(super) struct Store {
    db: Database,
    limits: ArchiveLimits,
}

fn database_error(error: impl std::fmt::Display) -> Error {
    Error::data(format!("command archive: {error}"))
}

impl Store {
    pub(super) fn open(path: &Path, limits: ArchiveLimits) -> Result<Self> {
        if limits.max_commands == 0 || limits.max_bytes == 0 {
            return Err(Error::invalid("command archive limits must be positive"));
        }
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
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.mode() & 0o077 != 0
            || meta.nlink() != 1
            || meta.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(Error::invalid(
                "history requires a private, owner-only regular file without hard links",
            ));
        }
        let db = Database::builder()
            .set_cache_size(4 << 20)
            .create_with_backend(FileBackend::new(file).map_err(database_error)?)
            .map_err(database_error)?;
        let store = Self { db, limits };
        store.append(&[])?;
        crate::recording::sync_parent_directory(path)?;
        Ok(store)
    }

    pub(super) fn append(&self, batch: &[ArchivedCommand]) -> Result<()> {
        let txn = self.db.begin_write().map_err(database_error)?;
        {
            let mut records = txn.open_table(COMMANDS).map_err(database_error)?;
            let mut totals = txn.open_table(TOTALS).map_err(database_error)?;
            let (mut cursor, mut bytes) = totals
                .get(0)
                .map_err(database_error)?
                .map(|v| v.value())
                .unwrap_or_default();
            let mut encoded = Vec::new();
            for entry in batch {
                encoded.clear();
                serde_json::to_writer(&mut encoded, entry)?;
                let size = encoded.len() as u64;
                if size > self.limits.max_bytes || encoded.len() > PAGE_BYTES {
                    return Err(Error::new(
                        ErrorKind::LimitExceeded,
                        "command exceeds archive record limit",
                    ));
                }
                cursor = cursor
                    .checked_add(1)
                    .ok_or_else(|| Error::data("archive cursor exhausted"))?;
                records
                    .insert(cursor, encoded.as_slice())
                    .map_err(database_error)?;
                bytes = bytes
                    .checked_add(size)
                    .ok_or_else(|| Error::data("invalid archive size"))?;
            }
            while bytes > self.limits.max_bytes
                || records.len().map_err(database_error)? > self.limits.max_commands
            {
                let (_, oldest) = records
                    .pop_first()
                    .map_err(database_error)?
                    .ok_or_else(|| Error::data("missing archive record"))?;
                bytes = bytes
                    .checked_sub(oldest.value().len() as u64)
                    .ok_or_else(|| Error::data("invalid archive size"))?;
            }
            totals.insert(0, (cursor, bytes)).map_err(database_error)?;
        }
        txn.commit().map_err(database_error)
    }

    pub(super) fn page(&self, after: u64, limit: usize) -> Result<Vec<(u64, ArchivedCommand)>> {
        if !(1..=256).contains(&limit) {
            return Err(Error::invalid("history page limit must be 1..=256"));
        }
        let Some(start) = after.checked_add(1) else {
            return Ok(Vec::new());
        };
        let txn = self.db.begin_read().map_err(database_error)?;
        let table = txn.open_table(COMMANDS).map_err(database_error)?;
        let mut entries = Vec::new();
        let mut remaining = PAGE_BYTES;
        for item in table.range(start..).map_err(database_error)?.take(limit) {
            let (key, value) = item.map_err(database_error)?;
            if value.value().len() > remaining {
                if entries.is_empty() {
                    return Err(Error::data("oversized archived command"));
                }
                break;
            }
            remaining -= value.value().len();
            entries.push((key.value(), serde_json::from_slice(value.value())?));
        }
        Ok(entries)
    }

    pub(super) fn query(
        &self,
        archive: uuid::Uuid,
        query: &super::ArchiveQuery,
        cursor: Option<&super::ArchiveCursor>,
        limit: usize,
        scan_limit: usize,
    ) -> Result<super::ArchivePage> {
        use crate::document::Order;
        use std::ops::Bound::{Excluded, Included, Unbounded};
        let txn = self.db.begin_read().map_err(database_error)?;
        let table = txn.open_table(COMMANDS).map_err(database_error)?;
        let totals = txn.open_table(TOTALS).map_err(database_error)?;
        let latest = totals
            .get(0)
            .map_err(database_error)?
            .map_or(0, |value| value.value().0);
        let high_water = cursor.map_or(latest, |cursor| cursor.high_water);
        if high_water > latest || cursor.is_some_and(|cursor| cursor.position > high_water) {
            return Err(Error::invalid("invalid history cursor position"));
        }
        let newest = query.query.order == Order::NewestFirst;
        let bounds = if newest {
            (
                Unbounded,
                cursor.map_or(Included(high_water), |cursor| Excluded(cursor.position)),
            )
        } else {
            (
                Excluded(cursor.map_or(0, |cursor| cursor.position)),
                Included(high_water),
            )
        };
        let mut range = table.range(bounds).map_err(database_error)?;
        let oldest_available = table
            .first()
            .map_err(database_error)?
            .map(|(key, _)| key.value());
        let mut commands = Vec::new();
        let mut scanned = 0;
        let mut remaining = PAGE_BYTES;
        let mut position = cursor.map_or(0, |cursor| cursor.position);
        let mut byte_bound = false;
        while scanned < scan_limit && commands.len() < limit {
            let item = if newest {
                range.next_back()
            } else {
                range.next()
            };
            let Some(item) = item else {
                break;
            };
            let (key, value) = item.map_err(database_error)?;
            if value.value().len() > remaining {
                if scanned == 0 {
                    return Err(Error::data("oversized archived command"));
                }
                byte_bound = true;
                break;
            }
            remaining -= value.value().len();
            scanned += 1;
            position = key.value();
            let command: ArchivedCommand = serde_json::from_slice(value.value())?;
            if (query.sources.is_empty() || query.sources.contains(&command.source))
                && query.query.matches(
                    command.reference,
                    command.boundary,
                    command.exit_code,
                    command.output.text(),
                )
            {
                commands.push((position, command));
            }
        }
        let more = byte_bound || range.next().transpose().map_err(database_error)?.is_some();
        let next = more.then(|| super::ArchiveCursor {
            archive,
            high_water,
            position,
            query: query.clone(),
        });
        Ok(super::ArchivePage {
            commands,
            next,
            scanned,
            oldest_available,
        })
    }
}
