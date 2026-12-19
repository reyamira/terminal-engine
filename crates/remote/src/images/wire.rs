use std::{borrow::Cow, collections::BTreeSet, sync::Arc};

use flate2::{Decompress, FlushDecompress, Status};

use super::{
    Batch, Delivery, Id, MAX_BYTES, MAX_RECORDS, MAX_TRANSFERS, Record, Resource, Transfer, invalid,
};
use crate::{
    Result,
    network::{self, Wire},
};

const VERSION: u8 = 1;
const MANIFEST_LIMIT: usize = 128 * 1024;
const CHUNK: usize = 64 * 1024;

#[derive(Clone)]
struct Blob {
    id: Id,
    raw: usize,
    encoded: usize,
    compressed: bool,
    patch: u8,
}

struct Manifest {
    records: Vec<Record>,
    blobs: Vec<Blob>,
}

struct Encoded<'a> {
    description: Blob,
    bytes: Cow<'a, [u8]>,
}

pub(crate) async fn send(
    wire: &mut Wire,
    batch: Batch,
    known: BTreeSet<Id>,
    delivery: &Delivery<'_>,
) -> Result<()> {
    let bandwidth = delivery.bandwidth(&known);
    let (manifest, blobs) = tokio::task::spawn_blocking(move || -> Result<_> {
        let prepared = prepare_for(&batch, &known, bandwidth)?;
        let manifest = encode_manifest(&batch.records, &prepared);
        let blobs = prepared
            .into_iter()
            .map(|blob| {
                let id = blob.description.id;
                let bytes = match blob.bytes {
                    Cow::Owned(bytes) => bytes::Bytes::from(bytes),
                    Cow::Borrowed(_) => bytes::Bytes::from_owner(batch.blobs[&id].clone()),
                };
                (id, bytes)
            })
            .collect::<Vec<_>>();
        Ok((manifest, blobs))
    })
    .await
    .map_err(|error| invalid(&format!("image encoder stopped: {error}")))??;
    network::send_bytes(wire, &manifest).await?;
    let measurement = delivery.start();
    let mut sent = 0;
    for (_, bytes) in &blobs {
        sent += bytes.len();
        for chunk in bytes.chunks(CHUNK) {
            network::send_bytes(wire, chunk).await?;
        }
    }
    if let Some((last, _)) = blobs.last() {
        delivery.record(*last, sent, measurement);
    }
    Ok(())
}

pub(crate) async fn receive_batch(wire: &mut Wire, cache: &super::Cache) -> Result<Batch> {
    let manifest = decode_manifest(&network::receive_bytes(wire).await?)?;
    let mut batch = Batch {
        records: manifest.records,
        ..Batch::default()
    };
    let bases = manifest
        .blobs
        .iter()
        .any(|blob| blob.patch != 0)
        .then(|| Arc::new(cache.clone()));
    for blob in manifest.blobs {
        let mut encoded = Vec::with_capacity(blob.encoded);
        while encoded.len() < blob.encoded {
            let chunk = network::receive_bytes(wire).await?;
            if chunk.is_empty() || chunk.len() > CHUNK || chunk.len() > blob.encoded - encoded.len()
            {
                return Err(invalid("invalid image content chunk"));
            }
            encoded.extend_from_slice(&chunk);
        }
        let id = blob.id;
        let bases = bases.clone();
        let bytes =
            tokio::task::spawn_blocking(move || decode_blob(&blob, encoded, bases.as_deref()))
                .await
                .map_err(|error| invalid(&format!("image decoder stopped: {error}")))??;
        batch.blobs.insert(id, bytes);
    }
    Ok(batch)
}

fn prepare_for<'a>(
    batch: &'a Batch,
    known: &BTreeSet<Id>,
    bandwidth: Option<u64>,
) -> Result<Vec<Encoded<'a>>> {
    let required = super::validate_batch(batch)?;
    if known.len() > MAX_TRANSFERS {
        return Err(invalid("too many known image hashes"));
    }
    let mut blobs = Vec::new();
    for id in required {
        if known.contains(&id) {
            continue;
        }
        let raw = batch
            .blobs
            .get(&id)
            .ok_or_else(|| invalid("missing image content"))?;
        let bases = batch.candidates(known);
        if let Some((base_id, base)) = super::patches::candidate(raw, bases)
            && let Some((patch, bytes)) = super::patches::encode(raw, base_id, base)
        {
            // Small edits already save at least 75% of the raw bytes. Avoid
            // compressing the whole frame just to compete with that patch.
            let small_edit = bytes.len() <= raw.len() / 4;
            let candidate = encode_blob(id, &bytes, bandwidth)?;
            let mut description = candidate.description;
            description.raw = raw.len();
            description.patch = patch;
            let payload = match candidate.bytes {
                Cow::Owned(compressed) => compressed,
                Cow::Borrowed(_) => bytes,
            };
            if !small_edit {
                let whole = encode_blob(id, raw, bandwidth)?;
                if whole.bytes.len() <= payload.len() {
                    blobs.push(whole);
                    continue;
                }
            }
            blobs.push(Encoded {
                description,
                bytes: Cow::Owned(payload),
            });
        } else {
            blobs.push(encode_blob(id, raw, bandwidth)?);
        }
    }
    Ok(blobs)
}

fn encode_blob(id: Id, raw: &[u8], bandwidth: Option<u64>) -> Result<Encoded<'_>> {
    let bytes = super::delivery::compress(raw, bandwidth)?.map_or(Cow::Borrowed(raw), Cow::Owned);
    Ok(Encoded {
        description: Blob {
            id,
            raw: raw.len(),
            encoded: bytes.len(),
            compressed: matches!(bytes, Cow::Owned(_)),
            patch: 0,
        },
        bytes,
    })
}

fn decode_blob(blob: &Blob, encoded: Vec<u8>, cache: Option<&super::Cache>) -> Result<Resource> {
    validate_blob(blob)?;
    if encoded.len() != blob.encoded {
        return Err(invalid("incorrect encoded image length"));
    }
    let mut bytes = if blob.compressed {
        // One extra byte detects expansion beyond the advertised size without
        // letting a compressed input choose an unbounded allocation.
        let initial = if blob.patch == 0 {
            blob.raw
        } else {
            blob.encoded.min(blob.raw)
        };
        let mut decoded = Vec::with_capacity(initial);
        let mut decoder = Decompress::new(true);
        let mut chunk = [0; CHUNK];
        loop {
            let before_in = decoder.total_in();
            let before_out = decoder.total_out();
            let available = chunk.len().min(blob.raw + 1 - decoded.len());
            let status = decoder
                .decompress(
                    &encoded[before_in as usize..],
                    &mut chunk[..available],
                    // Finish assumes all remaining output fits in this buffer.
                    FlushDecompress::None,
                )
                .map_err(|_| invalid("invalid compressed image content"))?;
            let written = (decoder.total_out() - before_out) as usize;
            let required = decoded.len() + written;
            if required > blob.raw {
                return Err(invalid("compressed image exceeds the decoded size limit"));
            }
            if required > decoded.capacity() {
                let capacity = decoded
                    .capacity()
                    .saturating_mul(2)
                    .max(required)
                    .min(blob.raw);
                decoded.reserve_exact(capacity - decoded.len());
            }
            decoded.extend_from_slice(&chunk[..written]);
            if status == Status::StreamEnd {
                if (blob.patch == 0 && decoded.len() != blob.raw)
                    || decoder.total_in() != encoded.len() as u64
                {
                    return Err(invalid(
                        "incorrect compressed image length or trailing content",
                    ));
                }
                break;
            }
            if before_in == decoder.total_in() && before_out == decoder.total_out() {
                return Err(invalid("truncated compressed image content"));
            }
        }
        decoded
    } else {
        encoded
    };
    if blob.patch != 0 {
        let id = super::patches::base_id(&bytes)?;
        let base = cache
            .and_then(|cache| cache.get(&id))
            .ok_or_else(|| invalid("missing image patch base"))?;
        bytes = super::patches::apply(blob.patch, blob.raw, &bytes, base)?;
    }
    Resource::verify(blob.id, Arc::from(bytes))
}

fn validate_blob(blob: &Blob) -> Result<()> {
    if blob.raw > MAX_BYTES
        || !matches!(blob.patch, 0 | 2 | 4)
        || (blob.compressed && (blob.encoded == 0 || blob.encoded >= blob.raw))
        || (!blob.compressed && blob.patch == 0 && blob.encoded != blob.raw)
        || (blob.patch != 0 && (blob.encoded == 0 || blob.encoded >= blob.raw))
    {
        return Err(invalid("invalid image content lengths"));
    }
    Ok(())
}

fn encode_manifest(records: &[Record], blobs: &[Encoded<'_>]) -> Vec<u8> {
    let transfers: usize = records.iter().map(|record| record.transfers.len()).sum();
    let mut bytes = Vec::with_capacity(9 + records.len() * 12 + transfers * 40 + blobs.len() * 49);
    bytes.push(VERSION);
    bytes.extend_from_slice(&(records.len() as u32).to_le_bytes());
    for record in records {
        bytes.extend_from_slice(&record.sequence.to_le_bytes());
        bytes.extend_from_slice(&(record.transfers.len() as u32).to_le_bytes());
        for transfer in &record.transfers {
            bytes.extend_from_slice(&(transfer.offset as u64).to_le_bytes());
            bytes.extend_from_slice(&transfer.id);
        }
    }
    bytes.extend_from_slice(&(blobs.len() as u32).to_le_bytes());
    for blob in blobs {
        bytes.extend_from_slice(&blob.description.id);
        bytes.extend_from_slice(&(blob.description.raw as u64).to_le_bytes());
        bytes.extend_from_slice(&(blob.description.encoded as u64).to_le_bytes());
        bytes.push(blob.description.patch + u8::from(blob.description.compressed));
    }
    bytes
}

fn decode_manifest(mut bytes: &[u8]) -> Result<Manifest> {
    if bytes.len() > MANIFEST_LIMIT || take::<1>(&mut bytes)?[0] != VERSION {
        return Err(invalid("invalid image manifest"));
    }
    let record_count = u32::from_le_bytes(take(&mut bytes)?) as usize;
    if record_count > MAX_RECORDS {
        return Err(invalid("too many image records"));
    }
    let mut records = Vec::with_capacity(record_count);
    let mut transfer_count = 0;
    for _ in 0..record_count {
        let sequence = u64::from_le_bytes(take(&mut bytes)?);
        let count = u32::from_le_bytes(take(&mut bytes)?) as usize;
        if count > MAX_TRANSFERS - transfer_count {
            return Err(invalid("too many image transfers"));
        }
        transfer_count += count;
        let mut transfers = Vec::with_capacity(count);
        for _ in 0..count {
            let offset = usize::try_from(u64::from_le_bytes(take(&mut bytes)?))
                .map_err(|_| invalid("image offset exceeds the platform limit"))?;
            transfers.push(Transfer {
                offset,
                id: take(&mut bytes)?,
            });
        }
        records.push(Record {
            sequence,
            transfers,
        });
    }
    let required = super::references(&records)?;
    let count = u32::from_le_bytes(take(&mut bytes)?) as usize;
    if count > required.len() {
        return Err(invalid("too many image content entries"));
    }
    let mut blobs = Vec::with_capacity(count);
    let mut previous = None;
    let mut total = 0;
    for _ in 0..count {
        let id = take(&mut bytes)?;
        let raw = usize::try_from(u64::from_le_bytes(take(&mut bytes)?))
            .map_err(|_| invalid("image content exceeds the platform limit"))?;
        let encoded = usize::try_from(u64::from_le_bytes(take(&mut bytes)?))
            .map_err(|_| invalid("image content exceeds the platform limit"))?;
        let encoding = take::<1>(&mut bytes)?[0];
        if encoding > 5 {
            return Err(invalid("invalid image compression"));
        }
        let blob = Blob {
            id,
            raw,
            encoded,
            compressed: encoding & 1 != 0,
            patch: encoding & !1,
        };
        validate_blob(&blob)?;
        if !required.contains(&id) || previous.is_some_and(|prior| prior >= id) {
            return Err(invalid(
                "image content entries must be referenced, unique, and ordered",
            ));
        }
        previous = Some(id);
        total += raw;
        if total > MAX_BYTES {
            return Err(invalid("image batch exceeds the decoded size limit"));
        }
        blobs.push(blob);
    }
    if !bytes.is_empty() {
        return Err(invalid("trailing image manifest content"));
    }
    Ok(Manifest { records, blobs })
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N]> {
    let (value, rest) = bytes
        .split_at_checked(N)
        .ok_or_else(|| invalid("truncated image manifest"))?;
    *bytes = rest;
    Ok(value.try_into().expect("fixed length image field"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_manifest_deduplicates_content_and_omits_known_hashes() {
        let raw: Arc<[u8]> = Arc::from(&b"opaque image bytes"[..]);
        let id = *blake3::hash(&raw).as_bytes();
        let batch = Batch {
            records: vec![Record {
                sequence: 7,
                transfers: vec![Transfer { offset: 3, id }, Transfer { offset: 27, id }],
            }],
            blobs: [(id, Resource::new(raw))].into(),
            ..Batch::default()
        };
        let encoded = prepare_for(&batch, &BTreeSet::new(), None).unwrap();
        assert_eq!(encoded.len(), 1);
        let manifest = decode_manifest(&encode_manifest(&batch.records, &encoded)).unwrap();
        assert_eq!(manifest.records, batch.records);
        assert_eq!(manifest.blobs.len(), 1);
        assert_eq!(
            decode_blob(&manifest.blobs[0], encoded[0].bytes.to_vec(), None)
                .unwrap()
                .as_slice(),
            b"opaque image bytes"
        );
        let known = prepare_for(&batch, &BTreeSet::from([id]), None).unwrap();
        assert!(
            decode_manifest(&encode_manifest(&batch.records, &known))
                .unwrap()
                .blobs
                .is_empty()
        );
    }

    #[test]
    fn content_corruption_and_incorrect_lengths_are_rejected() {
        let raw = b"opaque image bytes";
        let id = *blake3::hash(raw).as_bytes();
        let encoded = encode_blob(id, raw, None).unwrap();
        let mut corrupted = encoded.bytes.to_vec();
        corrupted[0] ^= 1;
        assert!(decode_blob(&encoded.description, corrupted, None).is_err());
        assert!(decode_blob(&encoded.description, Vec::new(), None).is_err());
        let mut manifest = encode_manifest(&[], &[]);
        manifest.push(0);
        assert!(decode_manifest(&manifest).is_err());
    }

    #[test]
    fn adaptive_encoding_preserves_small_and_large_blobs() {
        for size in [4096, CHUNK * 3 + 17] {
            let raw = vec![42; size];
            let id = *blake3::hash(&raw).as_bytes();
            for (rate, compressed) in [(1, true), (u64::MAX, false)] {
                let encoded = encode_blob(id, &raw, Some(rate)).unwrap();
                assert_eq!(encoded.description.compressed, compressed);
                assert_eq!(
                    decode_blob(&encoded.description, encoded.bytes.into_owned(), None)
                        .unwrap()
                        .as_slice(),
                    raw
                );
            }
        }
    }

    #[test]
    fn decompression_rejects_expansion_truncation_and_trailing_bytes() {
        let raw = vec![42; CHUNK * 3 + 17];
        let id = *blake3::hash(&raw).as_bytes();
        let mut encoded = encode_blob(id, &raw, Some(1)).unwrap();
        assert!(encoded.description.compressed);
        assert_eq!(
            decode_blob(&encoded.description, encoded.bytes.to_vec(), None)
                .unwrap()
                .as_slice(),
            raw
        );
        encoded.description.raw -= 1;
        assert!(decode_blob(&encoded.description, encoded.bytes.to_vec(), None).is_err());
        encoded.description.raw += 2;
        assert!(decode_blob(&encoded.description, encoded.bytes.to_vec(), None).is_err());
        encoded.description.raw -= 1;
        let mut truncated = encoded.bytes.to_vec();
        truncated.pop();
        encoded.description.encoded = truncated.len();
        assert!(decode_blob(&encoded.description, truncated, None).is_err());
        let mut trailing = encoded.bytes.to_vec();
        trailing.push(0);
        encoded.description.encoded = trailing.len();
        assert!(decode_blob(&encoded.description, trailing, None).is_err());
        encoded.description.raw = MAX_BYTES + 1;
        assert!(decode_blob(&encoded.description, Vec::new(), None).is_err());
    }

    #[test]
    fn manifest_bounds_are_checked_before_allocating_content() {
        let mut manifest = vec![VERSION];
        manifest.extend_from_slice(&((MAX_RECORDS + 1) as u32).to_le_bytes());
        assert!(decode_manifest(&manifest).is_err());
        let mut manifest = vec![VERSION];
        manifest.extend_from_slice(&1u32.to_le_bytes());
        manifest.extend_from_slice(&1u64.to_le_bytes());
        manifest.extend_from_slice(&((MAX_TRANSFERS + 1) as u32).to_le_bytes());
        assert!(decode_manifest(&manifest).is_err());
        let id = *blake3::hash(b"one").as_bytes();
        let other = *blake3::hash(b"two").as_bytes();
        let records = vec![Record {
            sequence: 1,
            transfers: vec![
                Transfer { offset: 0, id },
                Transfer {
                    offset: 1,
                    id: other,
                },
            ],
        }];
        let mut blobs = vec![
            Encoded {
                description: Blob {
                    id,
                    raw: MAX_BYTES,
                    encoded: MAX_BYTES,
                    compressed: false,
                    patch: 0,
                },
                bytes: Cow::Borrowed(&[]),
            },
            Encoded {
                description: Blob {
                    id: other,
                    raw: 1,
                    encoded: 1,
                    compressed: false,
                    patch: 0,
                },
                bytes: Cow::Borrowed(&[]),
            },
        ];
        blobs.sort_by_key(|blob| blob.description.id);
        assert!(decode_manifest(&encode_manifest(&records, &blobs)).is_err());
    }
}

#[cfg(test)]
#[path = "patch_tests.rs"]
mod patch_tests;
