use super::*;

fn batch(sequence: u64, bytes: &[u8]) -> Batch {
    let id = *blake3::hash(bytes).as_bytes();
    Batch {
        records: vec![Record {
            sequence,
            transfers: vec![Transfer { offset: 0, id }],
        }],
        blobs: [(id, Arc::from(bytes))].into(),
        ..Batch::default()
    }
}

#[test]
fn cache_resolves_content_across_batches_without_retransmission() {
    let first = batch(1, b"opaque image content");
    let id = first.records[0].transfers[0].id;
    let mut cache = Cache::default();
    assert_eq!(cache.insert_batch(&first).unwrap(), first.records);
    let second = Batch {
        records: vec![Record {
            sequence: 2,
            transfers: vec![Transfer { offset: 91, id }],
        }],
        blobs: BTreeMap::new(),
        ..Batch::default()
    };
    assert_eq!(cache.insert_batch(&second).unwrap(), second.records);
    assert_eq!(cache.ids(), BTreeSet::from([id]));
    assert_eq!(cache.get(&id), Some(&b"opaque image content"[..]));
}

#[test]
fn cache_rejects_unverified_or_missing_content_without_changing_entries() {
    let first = batch(1, b"valid content");
    let id = first.records[0].transfers[0].id;
    let mut cache = Cache::default();
    cache.insert_batch(&first).unwrap();
    let mut corrupt = first.clone();
    corrupt
        .blobs
        .insert(id, Arc::from(&b"corrupted content"[..]));
    assert!(cache.insert_batch(&corrupt).is_err());
    let mut missing = batch(2, b"unknown content");
    missing.blobs.clear();
    assert!(cache.insert_batch(&missing).is_err());
    assert_eq!(cache.ids(), BTreeSet::from([id]));
    assert_eq!(cache.get(&id), Some(&b"valid content"[..]));
}

#[test]
fn cache_evicts_old_entries_but_pins_every_current_reference() {
    let mut initial = Batch::default();
    let mut transfers = Vec::new();
    for value in 0..MAX_TRANSFERS {
        let bytes: Arc<[u8]> = Arc::from((value as u64).to_le_bytes());
        let id = *blake3::hash(&bytes).as_bytes();
        transfers.push(Transfer { offset: value, id });
        initial.blobs.insert(id, bytes);
    }
    initial.records.push(Record {
        sequence: 1,
        transfers,
    });
    let mut cache = Cache::default();
    cache.insert_batch(&initial).unwrap();
    // The insertion order follows sorted hashes; pin that first eviction candidate.
    let pinned = *cache.oldest.front().unwrap();
    let evicted = cache.oldest[1];
    let mut next = batch(2, b"new content");
    let new_id = next.records[0].transfers[0].id;
    next.records[0].transfers.push(Transfer {
        offset: 17,
        id: pinned,
    });
    cache.insert_batch(&next).unwrap();
    assert!(cache.get(&pinned).is_some());
    assert!(cache.get(&new_id).is_some());
    assert!(cache.get(&evicted).is_none());
    assert_eq!(cache.blobs.len(), MAX_TRANSFERS);
    assert_eq!(cache.ids().len(), 512);
    assert!(serde_json::to_vec(&cache.ids()).unwrap().len() < 64 * 1024);
}

#[test]
fn cache_rejects_excess_transfer_counts() {
    let mut batch = batch(1, b"content");
    let transfer = batch.records[0].transfers[0].clone();
    batch.records[0].transfers = vec![transfer; MAX_TRANSFERS + 1];
    let mut cache = Cache::default();
    assert!(cache.insert_batch(&batch).is_err());
    assert!(cache.ids().is_empty());
}
