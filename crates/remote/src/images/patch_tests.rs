use super::*;
use crate::images::Cache;

fn resource(width: u32, height: u32) -> terminal_engine::AcquiredImage {
    let mut state = 0x12345678u32;
    let pixels = (0..width * height * 4)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    terminal_engine::AcquiredImage {
        image_id: 17,
        image_number: 0,
        width,
        height,
        channels: 4,
        transient: false,
        pixels,
    }
}

fn batch(sequence: u64, image: &terminal_engine::AcquiredImage) -> Batch {
    let raw: Arc<[u8]> = Arc::from(postcard::to_stdvec(image).unwrap());
    let resource = crate::images::Resource::new(raw);
    let id = resource.id();
    Batch {
        records: vec![Record {
            sequence,
            transfers: vec![Transfer { offset: 9, id }],
        }],
        blobs: [(id, resource)].into(),
        ..Batch::default()
    }
}

#[test]
fn incremental_resources_reconstruct_and_forward_from_known_bases() {
    for rows in [false, true] {
        let original = resource(64, 64);
        let first = batch(1, &original);
        let base_id = first.records[0].transfers[0].id;
        let known = BTreeSet::from([base_id]);
        let mut changed = original.clone();
        if rows {
            for row in 0..64 {
                changed.pixels[row * 256 + 13] ^= 255;
            }
        } else {
            changed.pixels[1234] ^= 255;
        }
        let mut next = batch(2, &changed);
        next.bases = first.blobs.clone();
        let encoded = prepare_for(&next, &known, None).unwrap();
        assert_eq!(encoded[0].description.patch, if rows { 4 } else { 2 });
        assert!(encoded[0].bytes.len() < 2048);
        let manifest = decode_manifest(&encode_manifest(&next.records, &encoded)).unwrap();
        let mut intermediary = Cache::default();
        intermediary.insert_batch(&first).unwrap();
        let bytes = decode_blob(
            &manifest.blobs[0],
            encoded[0].bytes.to_vec(),
            Some(&intermediary),
        )
        .unwrap();
        let id = manifest.blobs[0].id;
        assert_eq!(bytes.as_slice(), next.blobs[&id].as_ref());
        let mut forwarded = Batch {
            records: manifest.records,
            blobs: [(id, bytes)].into(),
            ..Batch::default()
        };
        intermediary.complete(&mut forwarded, &known).unwrap();
        intermediary.insert_batch(&forwarded).unwrap();
        let outgoing = prepare_for(&forwarded, &known, None).unwrap();
        assert_ne!(outgoing[0].description.patch, 0);
        let mut receiver = Cache::default();
        receiver.insert_batch(&first).unwrap();
        assert_eq!(
            decode_blob(
                &outgoing[0].description,
                outgoing[0].bytes.to_vec(),
                Some(&receiver)
            )
            .unwrap()
            .as_slice(),
            next.blobs[&id].as_ref()
        );
    }
}

#[test]
fn large_full_frame_and_multi_chunk_patch_roundtrip() {
    let mut image = resource(512, 288);
    for pixel in image.pixels.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    let first = batch(1, &image);
    let full = prepare_for(&first, &BTreeSet::new(), None).unwrap();
    assert!(full[0].description.compressed);
    assert_eq!(
        decode_blob(&full[0].description, full[0].bytes.to_vec(), None)
            .unwrap()
            .as_slice(),
        first.blobs.values().next().unwrap().as_ref()
    );
    let mut cache = Cache::default();
    cache.insert_batch(&first).unwrap();
    image.pixels[100..100 + CHUNK * 2].fill(42);
    let mut update = batch(2, &image);
    update.bases = first.blobs.clone();
    let delta = prepare_for(&update, &cache.ids(), None).unwrap();
    assert!(delta[0].description.compressed && delta[0].description.patch != 0);
    assert_eq!(
        decode_blob(&delta[0].description, delta[0].bytes.to_vec(), Some(&cache))
            .unwrap()
            .as_slice(),
        update.blobs.values().next().unwrap().as_ref()
    );
}

#[test]
fn patches_require_known_compatible_bases_and_verify_reconstructed_hashes() {
    let mut original = resource(64, 64);
    let first = batch(1, &original);
    let base_id = first.records[0].transfers[0].id;
    original.pixels[99] ^= 1;
    let mut next = batch(2, &original);
    next.bases = first.blobs.clone();
    assert_eq!(
        prepare_for(&next, &BTreeSet::new(), None).unwrap()[0]
            .description
            .patch,
        0
    );
    let encoded = prepare_for(&next, &BTreeSet::from([base_id]), None).unwrap();
    let patch = &encoded[0];
    assert!(decode_blob(&patch.description, patch.bytes.to_vec(), None).is_err());
    let mut cache = Cache::default();
    cache.insert_batch(&first).unwrap();
    let mut bad_hash = patch.description.clone();
    bad_hash.id[0] ^= 1;
    assert!(decode_blob(&bad_hash, patch.bytes.to_vec(), Some(&cache)).is_err());
    // Equal byte lengths alone do not make two pixel shapes compatible.
    let mut different_shape = batch(3, &resource(128, 32));
    different_shape.bases = first.blobs.clone();
    assert_eq!(
        prepare_for(&different_shape, &BTreeSet::from([base_id]), None).unwrap()[0]
            .description
            .patch,
        0
    );
}

#[test]
fn patch_bounds_order_and_trailing_content_are_rejected() {
    let original = resource(64, 64);
    let base = postcard::to_stdvec(&original).unwrap();
    let id = *blake3::hash(&base).as_bytes();
    let mut changed = original.clone();
    changed.pixels[99] ^= 1;
    let target = postcard::to_stdvec(&changed).unwrap();
    let (_, mut prefix) = crate::images::patches::encode(&target, id, &base).unwrap();
    prefix[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(crate::images::patches::apply(2, target.len(), &prefix, &base).is_err());
    let mut rows = id.to_vec();
    rows.extend_from_slice(&2u32.to_le_bytes());
    for offset in [10u64, 9] {
        rows.extend_from_slice(&offset.to_le_bytes());
        rows.extend_from_slice(&1u32.to_le_bytes());
        rows.push(42);
    }
    assert!(crate::images::patches::apply(4, base.len(), &rows, &base).is_err());
    rows[36..44].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(crate::images::patches::apply(4, base.len(), &rows, &base).is_err());
    rows.truncate(36);
    assert!(crate::images::patches::apply(4, base.len(), &rows, &base).is_err());
}

#[test]
fn forwarded_deduplicated_resources_remain_available_for_next_hop() {
    let first = batch(1, &resource(8, 8));
    let mut cache = Cache::default();
    cache.insert_batch(&first).unwrap();
    let mut forwarded = Batch {
        records: first.records.clone(),
        ..Batch::default()
    };
    cache.complete(&mut forwarded, &BTreeSet::new()).unwrap();
    let outgoing = prepare_for(&forwarded, &BTreeSet::new(), None).unwrap();
    assert_eq!(outgoing.len(), 1);
    assert_eq!(
        decode_blob(&outgoing[0].description, outgoing[0].bytes.to_vec(), None)
            .unwrap()
            .as_slice(),
        first.blobs.values().next().unwrap().as_ref()
    );
}

#[test]
fn compressed_patches_reject_truncation_and_trailing_content() {
    let original = resource(64, 64);
    let first = batch(1, &original);
    let id = first.records[0].transfers[0].id;
    let mut changed = original.clone();
    for row in 0..64 {
        changed.pixels[row * 256 + 13] ^= 255;
    }
    let mut next = batch(2, &changed);
    next.bases = first.blobs.clone();
    let encoded = prepare_for(&next, &BTreeSet::from([id]), None).unwrap();
    let patch = &encoded[0];
    assert!(patch.description.compressed);
    let mut cache = Cache::default();
    cache.insert_batch(&first).unwrap();
    let mut truncated = patch.bytes.to_vec();
    truncated.pop();
    let mut description = patch.description.clone();
    description.encoded = truncated.len();
    assert!(decode_blob(&description, truncated, Some(&cache)).is_err());
    let mut trailing = patch.bytes.to_vec();
    trailing.push(0);
    description.encoded = trailing.len();
    assert!(decode_blob(&description, trailing, Some(&cache)).is_err());
    let base = first.blobs[&id].as_ref();
    let target = next.blobs.values().next().unwrap().as_ref();
    let (mode, mut rows) = crate::images::patches::encode(target, id, base).unwrap();
    rows.push(0);
    assert!(crate::images::patches::apply(mode, target.len(), &rows, base).is_err());
}

#[test]
fn prefix_updates_can_replace_variable_length_image_metadata() {
    let original = resource(64, 64);
    let first = batch(1, &original);
    let id = first.records[0].transfers[0].id;
    let mut changed = original.clone();
    changed.image_id = 1_000_000;
    let mut next = batch(2, &changed);
    next.bases = first.blobs.clone();
    let encoded = prepare_for(&next, &BTreeSet::from([id]), None).unwrap();
    assert_eq!(encoded[0].description.patch, 2);
    let mut cache = Cache::default();
    cache.insert_batch(&first).unwrap();
    assert_eq!(
        decode_blob(
            &encoded[0].description,
            encoded[0].bytes.to_vec(),
            Some(&cache)
        )
        .unwrap()
        .as_slice(),
        next.blobs.values().next().unwrap().as_ref()
    );
}

#[test]
fn growing_caches_patch_against_the_latest_frame_and_forward_cached_repeats() {
    let mut image = resource(64, 64);
    let first = batch(1, &image);
    let first_id = first.records[0].transfers[0].id;
    let mut cache = Cache::default();
    cache.insert_batch(&first).unwrap();
    let mut latest = first_id;
    for sequence in 2..=40u64 {
        image.pixels[sequence as usize * 7] ^= 255;
        let mut update = batch(sequence, &image);
        let known = cache.ids();
        cache.complete(&mut update, &known).unwrap();
        let encoded = prepare_for(&update, &known, None).unwrap();
        assert_eq!(encoded[0].description.patch, 2);
        let decoded = if encoded[0].description.compressed {
            let mut decoder = flate2::read::ZlibDecoder::new(encoded[0].bytes.as_ref());
            let mut patch = Vec::new();
            std::io::Read::read_to_end(&mut decoder, &mut patch).unwrap();
            patch
        } else {
            encoded[0].bytes.to_vec()
        };
        assert_eq!(crate::images::patches::base_id(&decoded).unwrap(), latest);
        assert!(encoded[0].bytes.len() < 128);
        assert_eq!(
            decode_blob(
                &encoded[0].description,
                encoded[0].bytes.to_vec(),
                Some(&cache)
            )
            .unwrap()
            .as_slice(),
            update.blobs.values().next().unwrap().as_slice(),
        );
        latest = update.records[0].transfers[0].id;
        cache.insert_batch(&update).unwrap();
    }

    // A repeated old frame becomes the newest base, even without incoming bytes.
    let repeated = Batch {
        records: vec![Record {
            sequence: 41,
            transfers: vec![Transfer {
                offset: 9,
                id: first_id,
            }],
        }],
        ..Batch::default()
    };
    cache.insert_batch(&repeated).unwrap();
    let mut forwarded = repeated.clone();
    cache.complete(&mut forwarded, &BTreeSet::new()).unwrap();
    let outgoing = prepare_for(&forwarded, &BTreeSet::new(), None).unwrap();
    assert_eq!(
        decode_blob(&outgoing[0].description, outgoing[0].bytes.to_vec(), None)
            .unwrap()
            .as_slice(),
        first.blobs[&first_id].as_slice(),
    );
    let mut changed = resource(64, 64);
    changed.pixels[512] ^= 255;
    let mut next = batch(42, &changed);
    let known = cache.ids();
    cache.complete(&mut next, &known).unwrap();
    let (id, base) = crate::images::patches::candidate(
        next.blobs.values().next().unwrap().as_slice(),
        next.candidates(&known),
    )
    .unwrap();
    assert_eq!(id, first_id);
    assert_eq!(base, first.blobs[&first_id].as_slice());
}

#[test]
fn manually_assembled_batches_use_record_order_before_hash_order() {
    let mut image = resource(8, 8);
    let first = batch(1, &image);
    let first_id = first.records[0].transfers[0].id;
    image.pixels[13] ^= 255;
    let second = batch(2, &image);
    let second_id = second.records[0].transfers[0].id;
    image.pixels[71] ^= 255;
    let mut update = batch(3, &image);
    update
        .records
        .splice(0..0, first.records.iter().chain(&second.records).cloned());
    update.blobs.extend(first.blobs);
    update.blobs.extend(second.blobs);
    let known = BTreeSet::from([first_id, second_id]);
    assert_eq!(
        crate::images::patches::candidate(
            update.blobs[&update.records[2].transfers[0].id].as_slice(),
            update.candidates(&known),
        )
        .unwrap()
        .0,
        second_id,
    );
}
