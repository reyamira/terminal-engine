use serde::Deserialize;

use super::{Id, Result, invalid};

#[derive(Deserialize)]
struct Image<'a> {
    image_id: u32,
    image_number: u32,
    width: u32,
    height: u32,
    channels: u8,
    transient: bool,
    #[serde(borrow)]
    pixels: &'a [u8],
}

impl Image<'_> {
    fn shape(&self) -> (u32, u32, u8) {
        (self.width, self.height, self.channels)
    }
}

fn image(raw: &[u8]) -> Option<Image<'_>> {
    let image: Image<'_> = postcard::from_bytes(raw).ok()?;
    if image.width == 0
        || image.height == 0
        || image.width > 10000
        || image.height > 10000
        || !matches!(image.channels, 3 | 4)
        || u64::from(image.width) * u64::from(image.height) * u64::from(image.channels)
            != image.pixels.len() as u64
    {
        return None;
    }
    Some(image)
}

pub(super) fn candidate<'a>(
    raw: &[u8],
    newest_first: impl Iterator<Item = (&'a Id, &'a [u8])>,
) -> Option<(Id, &'a [u8])> {
    let target = image(raw)?;
    let mut fallback = None;
    for (id, bytes) in newest_first {
        let Some(base) = image(bytes) else { continue };
        if base.shape() != target.shape() {
            continue;
        }
        if (base.image_id, base.image_number, base.transient)
            == (target.image_id, target.image_number, target.transient)
        {
            return Some((*id, bytes));
        }
        fallback.get_or_insert((*id, bytes));
    }
    fallback
}

// Modes retain the existing manifest layout: 0/1 are whole raw/zlib blobs,
// 2/3 are prefix/suffix patches, and 4/5 are ordered row-span patches.
pub(super) fn encode(raw: &[u8], id: Id, base: &[u8]) -> Option<(u8, Vec<u8>)> {
    let prefix = raw.iter().zip(base).take_while(|(a, b)| a == b).count();
    let suffix = raw[prefix..]
        .iter()
        .rev()
        .zip(base[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let middle = &raw[prefix..raw.len() - suffix];
    let prefix_size = 48 + middle.len();
    let prefix_patch = || {
        let mut bytes = Vec::with_capacity(prefix_size);
        bytes.extend_from_slice(&id);
        bytes.extend_from_slice(&(prefix as u64).to_le_bytes());
        bytes.extend_from_slice(&(suffix as u64).to_le_bytes());
        bytes.extend_from_slice(middle);
        (2, bytes)
    };
    if raw.len() != base.len() {
        return (prefix_size < raw.len()).then(prefix_patch);
    }
    let target = image(raw).expect("candidate is an acquired image");
    let stride = target.width as usize * target.channels as usize;
    let header = raw.len() - target.pixels.len();
    let spans = || {
        // Treat metadata separately; pixel row offsets remain unchanged.
        std::iter::once((0, header))
            .chain(
                (header..raw.len())
                    .step_by(stride)
                    .map(move |start| (start, start + stride)),
            )
            .filter_map(|(start, end)| {
                let a = &raw[start..end];
                let b = &base[start..end];
                let left = a.iter().zip(b).take_while(|(a, b)| a == b).count();
                if left == a.len() {
                    return None;
                }
                let right = a[left..]
                    .iter()
                    .rev()
                    .zip(b[left..].iter().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                Some((start + left, end - right))
            })
    };
    let (row_size, count) = spans().fold((36, 0u32), |(size, count), (start, end)| {
        (size + 12 + end - start, count + 1)
    });
    if row_size >= prefix_size {
        return (prefix_size < raw.len()).then(prefix_patch);
    }
    if row_size >= raw.len() {
        return None;
    }
    let mut bytes = Vec::with_capacity(row_size);
    bytes.extend_from_slice(&id);
    bytes.extend_from_slice(&count.to_le_bytes());
    for (start, end) in spans() {
        bytes.extend_from_slice(&(start as u64).to_le_bytes());
        bytes.extend_from_slice(&((end - start) as u32).to_le_bytes());
        bytes.extend_from_slice(&raw[start..end]);
    }
    Some((4, bytes))
}

pub(super) fn base_id(bytes: &[u8]) -> Result<Id> {
    bytes
        .get(..32)
        .ok_or_else(|| invalid("truncated image patch base"))?
        .try_into()
        .map_err(|_| invalid("invalid image patch base"))
}
pub(super) fn apply(mode: u8, raw_len: usize, mut patch: &[u8], base: &[u8]) -> Result<Vec<u8>> {
    let _ = take::<32>(&mut patch)?;
    let bytes = match mode {
        2 => {
            let prefix = size(&mut patch)?;
            let suffix = size(&mut patch)?;
            let retained = prefix
                .checked_add(suffix)
                .ok_or_else(|| invalid("image patch overflow"))?;
            if retained > base.len() || retained.checked_add(patch.len()) != Some(raw_len) {
                return Err(invalid("invalid image replacement bounds"));
            }
            let mut bytes = Vec::with_capacity(raw_len);
            bytes.extend_from_slice(&base[..prefix]);
            bytes.extend_from_slice(patch);
            bytes.extend_from_slice(&base[base.len() - suffix..]);
            bytes
        }
        4 => {
            if base.len() != raw_len {
                return Err(invalid("image row patch base length mismatch"));
            }
            let count = u32::from_le_bytes(take(&mut patch)?) as usize;
            if count == 0 || count > patch.len() / 13 {
                return Err(invalid("invalid image row patch count"));
            }
            let mut bytes = base.to_vec();
            let mut previous = 0;
            for _ in 0..count {
                let start = size(&mut patch)?;
                let len = u32::from_le_bytes(take(&mut patch)?) as usize;
                let end = start
                    .checked_add(len)
                    .ok_or_else(|| invalid("image row patch overflow"))?;
                if len == 0 || start < previous || end > raw_len || len > patch.len() {
                    return Err(invalid("invalid image row patch bounds"));
                }
                bytes[start..end].copy_from_slice(&patch[..len]);
                patch = &patch[len..];
                previous = end;
            }
            if !patch.is_empty() {
                return Err(invalid("trailing image row patch content"));
            }
            bytes
        }
        _ => return Err(invalid("invalid image patch mode")),
    };
    let old = image(base).ok_or_else(|| invalid("invalid image patch base shape"))?;
    let new = image(&bytes).ok_or_else(|| invalid("invalid patched image shape"))?;
    if old.shape() != new.shape() {
        return Err(invalid("incompatible image patch shape"));
    }
    Ok(bytes)
}

fn size(bytes: &mut &[u8]) -> Result<usize> {
    usize::try_from(u64::from_le_bytes(take(bytes)?))
        .map_err(|_| invalid("image patch exceeds platform bounds"))
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N]> {
    let (value, rest) = bytes
        .split_at_checked(N)
        .ok_or_else(|| invalid("truncated image patch"))?;
    *bytes = rest;
    Ok(value.try_into().expect("fixed length image patch field"))
}
