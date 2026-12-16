use super::{Transfer, invalid};
use crate::{
    Error, Result,
    artifact::{Range, digest},
    network,
};
use bao_tree::{
    ChunkRanges,
    io::{outboard::PreOrderMemOutboard, sync::encode_ranges_validated},
};
use iroh_blobs::{
    Hash,
    protocol::{GetRequest, Request},
    store::IROH_BLOCK_SIZE,
};

// At most one 64KiB cache range plus its bounded Bao encoding is live per permit.
// No store, blocking worker, task, or runtime is created for a transfer.
fn encode(bytes: &[u8]) -> Result<Vec<u8>> {
    let outboard = PreOrderMemOutboard::create(bytes, IROH_BLOCK_SIZE);
    let mut encoded = Vec::with_capacity(8 + bytes.len() + outboard.data.len());
    encoded.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    encode_ranges_validated(bytes, &outboard, &ChunkRanges::all(), &mut encoded)
        .map_err(|error| invalid(&format!("blob encoding failed: {error}")))?;
    Ok(encoded)
}

pub(crate) async fn send<F, Fut>(
    wire: &mut network::Wire,
    transfer: &Transfer,
    mut range: F,
    valid: impl Fn() -> bool,
    handshake: std::time::Duration,
) -> Result<()>
where
    F: FnMut(u64) -> Fut,
    Fut: Future<Output = Result<Range>>,
{
    let hashes = transfer.hashes();
    let request = GetRequest::all(Hash::new(&hashes));
    let (writer, reader) = wire.blob_streams()?;
    let (received, _) = tokio::time::timeout(handshake, Request::read_async(reader))
        .await
        .map_err(|_| Error::Busy)??;
    // No open-hash reads, child traversal, push, or availability observation.
    if received != Request::Get(request) {
        return Err(Error::Denied);
    }
    if !valid() {
        return Err(Error::Denied);
    }
    writer
        .write_chunk(encode(&hashes)?.into())
        .await
        .map_err(|error| Error::Disconnected(error.to_string()))?;
    for wanted in &transfer.ranges {
        // Do not prefetch before Get: the owner can unshare a session or revoke
        // recording export while an admitted client is still completing its handshake.
        let range = tokio::select! {
            biased;
            _ = writer.stopped() => return Err(Error::Disconnected("blob receiver stopped".into())),
            result = range(wanted.offset) => result?,
        };
        if range.id != transfer.id
            || range.offset != wanted.offset
            || range.bytes.len() != transfer.length(wanted.offset)
            || digest(&range.bytes) != wanted.hash
        {
            return Err(invalid("blob range identity or content mismatch"));
        }
        let encoded = encode(&range.bytes)?;
        if !valid() {
            return Err(Error::Denied);
        }
        writer
            .write_chunk(encoded.into())
            .await
            .map_err(|error| Error::Disconnected(error.to_string()))?;
    }
    if !valid() {
        return Err(Error::Denied);
    }
    writer
        .finish()
        .map_err(|error| Error::Disconnected(error.to_string()))?;
    match writer.stopped().await {
        Ok(None) => {}
        _ => return Err(Error::Disconnected("blob receiver stopped".into())),
    }
    wire.blob_finished();
    Ok(())
}
