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
