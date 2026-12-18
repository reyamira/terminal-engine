use super::*;

fn catalog(host: &SecretKey, recipient: EndpointId) -> Catalog {
    let entry = DirectoryEntry {
        host: host.public(),
        sessions: vec![],
        expires: now() + MINUTE,
    };
    let bytes = entry.content().unwrap();
    let record = Record::new_current(
        (*blake3::hash(&bytes).as_bytes()).into(),
        bytes.len() as u64,
    );
    Catalog::sign(host, recipient, entry, record)
}

#[test]
fn signed_directory_is_bound_to_host_recipient_and_payload() {
    let host = SecretKey::generate();
    let recipient = SecretKey::generate().public();
    let mut record = catalog(&host, recipient);
    record.verify(host.public(), recipient).unwrap();
    assert!(
        record
            .verify(SecretKey::generate().public(), recipient)
            .is_err()
    );
    assert!(
        record
            .verify(host.public(), SecretKey::generate().public())
            .is_err()
    );
    record.entry.expires += 10;
    assert!(record.verify(host.public(), recipient).is_err());
}

#[tokio::test]
async fn forgotten_contact_cannot_be_restored_by_late_disk_work() {
    let root = tempfile::tempdir().unwrap();
    let host = SecretKey::generate();
    let recipient = SecretKey::generate().public();
    let record = catalog(&host, recipient);
    let cache = cache::Cache::open(root.path()).await.unwrap();
    let bytes = serde_json::to_vec(&record).unwrap();
    cache
        .replace(host.public(), Some(bytes.clone()), None)
        .await
        .unwrap();
    drop(cache);
    let cache = cache::Cache::open(root.path()).await.unwrap();
    cache
        .load(host.public())
        .await
        .unwrap()
        .unwrap()
        .verify(host.public(), recipient)
        .unwrap();
    let forgotten = CancellationToken::new();
    forgotten.cancel();
    cache.replace(host.public(), None, None).await.unwrap();
    assert!(matches!(
        cache
            .replace(host.public(), Some(bytes), Some(forgotten))
            .await,
        Err(Error::Denied)
    ));
    assert!(cache.load(host.public()).await.unwrap().is_none());
}

#[tokio::test]
async fn unknown_directory_cache_format_is_not_replaced_with_an_empty_catalog() {
    use redb::{Database, TableDefinition, backends::FileBackend};
    use std::{fs::File, os::unix::fs::OpenOptionsExt};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("directory.redb");
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    let db = Database::builder()
        .create_with_backend(FileBackend::new(file))
        .unwrap();
    let txn = db.begin_write().unwrap();
    const FUTURE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("terminal-directory-v2");
    txn.open_table(FUTURE)
        .unwrap()
        .insert(b"host".as_slice(), b"catalog".as_slice())
        .unwrap();
    txn.commit().unwrap();
    drop(db);
    assert!(cache::Cache::open(root.path()).await.is_err());
    let db = Database::builder()
        .create_with_backend(FileBackend::new(
            File::options().read(true).write(true).open(&path).unwrap(),
        ))
        .unwrap();
    use redb::{ReadableDatabase, ReadableTable};
    let txn = db.begin_read().unwrap();
    assert_eq!(
        txn.open_table(FUTURE)
            .unwrap()
            .get(b"host".as_slice())
            .unwrap()
            .unwrap()
            .value(),
        b"catalog"
    );
}
