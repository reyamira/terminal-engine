use super::{Catalog, invalid};
use crate::{EndpointId, Error, Result};
use redb::{
    Database, ReadableDatabase, ReadableTable, TableDefinition, TableHandle, backends::FileBackend,
};
use std::{
    fs::File,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const RECORDS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("terminal-directory-v1");

// Serialize disk operations, not network requests. A cancelled caller leaves the
// permit with the actual blocking job, including during forget and shutdown.
pub(super) struct Cache(Arc<Mutex<Database>>);

impl Cache {
    pub async fn open(path: &Path) -> Result<Self> {
        let path = path.join("directory.redb");
        tokio::task::spawn_blocking(move || {
            let directory = File::open(path.parent().unwrap())?;
            let file = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(
                    (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
                )
                .open(&path)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.mode() & 0o077 != 0 || metadata.nlink() != 1 {
                return Err(Error::Invalid(
                    "directory cache must be a private regular file".into(),
                ));
            }
            let db = Database::builder()
                .set_cache_size(2 * 1024 * 1024)
                .create_with_backend(FileBackend::new(file))
                .map_err(invalid)?;
            let txn = db.begin_write().map_err(invalid)?;
            for table in txn.list_tables().map_err(invalid)? {
                if table.name() != RECORDS.name() {
                    return Err(invalid("unsupported directory cache schema"));
                }
            }
            if txn
                .list_multimap_tables()
                .map_err(invalid)?
                .next()
                .is_some()
            {
                return Err(invalid("unsupported directory cache schema"));
            }
            txn.open_table(RECORDS).map_err(invalid)?;
            txn.commit().map_err(invalid)?;
            directory.sync_all()?;
            Ok(Self(Arc::new(Mutex::new(db))))
        })
        .await
        .map_err(invalid)?
    }

    pub async fn load(&self, host: EndpointId) -> Result<Option<Catalog>> {
        let db = self.0.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let txn = db.begin_read().map_err(invalid)?;
            let table = txn.open_table(RECORDS).map_err(invalid)?;
            table
                .get(host.as_bytes().as_slice())
                .map_err(invalid)?
                .map(|data| serde_json::from_slice(data.value()).map_err(invalid))
                .transpose()
        })
        .await
        .map_err(invalid)?
    }

    pub async fn replace(
        &self,
        host: EndpointId,
        value: Option<Vec<u8>>,
        forgotten: Option<CancellationToken>,
    ) -> Result<()> {
        let db = self.0.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            if forgotten.is_some_and(|end| end.is_cancelled()) {
                return Err(Error::Denied);
            }
            let txn = db.begin_write().map_err(invalid)?;
            {
                let mut table = txn.open_table(RECORDS).map_err(invalid)?;
                let key = host.as_bytes().as_slice();
                if let Some(bytes) = value {
                    table.insert(key, bytes.as_slice()).map_err(invalid)?;
                } else {
                    table.remove(key).map_err(invalid)?;
                }
            }
            txn.commit().map_err(invalid)
        })
        .await
        .map_err(invalid)?
    }
}
