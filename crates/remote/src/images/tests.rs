use super::*;

fn batch(sequence: u64, bytes: &[u8]) -> Batch {
    let resource = Resource::new(Arc::from(bytes));
    let id = resource.id();
    Batch {
        records: vec![Record {
            sequence,
            transfers: vec![Transfer { offset: 0, id }],
        }],
        blobs: [(id, resource)].into(),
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
    assert!(Resource::verify(id, Arc::from(&b"corrupted content"[..])).is_err());
    let mut corrupt = first.clone();
    corrupt
        .blobs
        .insert(id, Resource::new(Arc::from(&b"corrupted content"[..])));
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
        let resource = Resource::new(bytes);
        let id = resource.id();
        transfers.push(Transfer { offset: value, id });
        initial.blobs.insert(id, resource);
    }
    initial.records.push(Record {
        sequence: 1,
        transfers,
    });
    let mut cache = Cache::default();
    cache.insert_batch(&initial).unwrap();
    // Pin the oldest resource before the next insertion needs an eviction.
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

#[test]
fn cache_advertises_old_resources_again_after_cached_repeats() {
    let mut cache = Cache::default();
    let first = batch(1, b"first resource");
    let first_id = first.records[0].transfers[0].id;
    cache.insert_batch(&first).unwrap();
    for value in 0..600u64 {
        cache
            .insert_batch(&batch(value + 2, &value.to_le_bytes()))
            .unwrap();
    }
    assert!(!cache.ids().contains(&first_id));
    let repeated = Batch {
        records: vec![Record {
            sequence: 602,
            transfers: vec![Transfer {
                offset: 1,
                id: first_id,
            }],
        }],
        ..Batch::default()
    };
    cache.insert_batch(&repeated).unwrap();
    assert!(cache.ids().contains(&first_id));
    let mut forwarded = repeated;
    cache.complete(&mut forwarded, &cache.ids()).unwrap();
    assert!(std::ptr::eq(
        forwarded.blobs[&first_id].as_slice(),
        first.blobs[&first_id].as_slice(),
    ));
    assert_eq!(
        forwarded.candidates(&cache.ids()).next().unwrap().0,
        &first_id
    );
}

#[test]
fn verified_resources_keep_integrity_across_shared_owners_and_batch_keys() {
    let original = b"verified image content";
    let mut source: Arc<[u8]> = Arc::from(&original[..]);
    let id = *blake3::hash(&source).as_bytes();
    let resource = Resource::verify(id, Arc::clone(&source)).unwrap();
    Arc::make_mut(&mut source)[0] ^= 1;
    assert_eq!(resource.as_slice(), original);
    assert!(Resource::verify(id, source).is_err());

    let mut cache = Cache::default();
    let mut valid = batch(1, original);
    valid.blobs.insert(id, resource);
    cache.insert_batch(&valid).unwrap();
    let mut invalid_base = valid.clone();
    invalid_base.bases.insert([0; 32], valid.blobs[&id].clone());
    assert!(cache.insert_batch(&invalid_base).is_err());
    assert!(cache.complete(&mut invalid_base, &BTreeSet::new()).is_err());
    let mut wrong_key = valid.clone();
    wrong_key
        .blobs
        .insert(id, Resource::new(Arc::from(&b"other"[..])));
    assert!(cache.insert_batch(&wrong_key).is_err());
    assert_eq!(cache.get(&id), Some(&original[..]));
}
