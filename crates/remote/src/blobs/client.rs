use super::{DEADLINE, Transfer, Wanted, invalid};
use crate::{
    CHUNK, Client, Error, Response, Result,
    artifact::{Id, Manifest, Range, destination, digest},
    network,
};
use iroh_blobs::{
    Hash,
    get::fsm::{AtConnected, ConnectedNext, EndBlobNext},
    protocol::GetRequest,
};
use std::io::SeekFrom;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

impl Client {
    /// Download an export with Iroh Blobs verified streaming, without a public blob ALPN.
    /// Requires the `blobs` feature on both peers and history access to the attachment.
    /// Reuses the host's bounded export cache; no blob store is created.
    ///
    /// The destination must be an exclusive read/write regular file, without append.
    /// Verified existing ranges are skipped. Cancellation preserves completed ranges.
    /// Success verifies the whole file and syncs it. Calls are not automatically replayed.
    /// Four concurrent transfers per server, two per client. A new connection
    /// resets the 256 MiB payload quota, which includes failed attempts.
    pub async fn download_artifact_blobs(
        &self,
        manifest: &Manifest,
        file: &mut std::fs::File,
    ) -> Result<()> {
        self.negotiated_protocol()
            .await?
            .require("artifact_blobs")?;
        manifest.validate()?;
        let _permit = self.blob_permit()?;
        let mut file = destination(file).await?;
        let existing = file.metadata().await?.len();
        let mut buffer = vec![0; CHUNK];
        let mut ranges = Vec::new();
        for (index, expected) in manifest.chunks.iter().enumerate() {
            let offset = index as u64 * CHUNK as u64;
            let length = (manifest.size - offset).min(CHUNK as u64) as usize;
            let valid = if existing >= offset + length as u64 {
                file.seek(SeekFrom::Start(offset)).await?;
                file.read_exact(&mut buffer[..length]).await?;
                digest(&buffer[..length]) == *expected
            } else {
                false
            };
            if !valid {
                ranges.push(Wanted {
                    offset,
                    hash: *expected,
                });
            }
        }
        if !ranges.is_empty() {
            let transfer = Transfer {
                session: manifest.session,
                id: manifest.id,
                size: manifest.size,
                ranges,
            };
            tokio::time::timeout(DEADLINE, self.receive_blobs(manifest, &transfer, &mut file))
                .await
                .map_err(|_| Error::Busy)??;
        }
        // Verify the stored bytes, not just buffers delivered by the decoder.
        let mut content = blake3::Hasher::new();
        file.flush().await?;
        file.seek(SeekFrom::Start(0)).await?;
        for (index, expected) in manifest.chunks.iter().enumerate() {
            let offset = index as u64 * CHUNK as u64;
            let length = (manifest.size - offset).min(CHUNK as u64) as usize;
            file.read_exact(&mut buffer[..length]).await?;
            if digest(&buffer[..length]) != *expected {
                return Err(invalid("stored blob range failed verification"));
            }
            content.update(&buffer[..length]);
        }
        if Id(*content.finalize().as_bytes()) != manifest.id {
            return Err(invalid("artifact content failed verification"));
        }
        file.set_len(manifest.size).await?;
        file.sync_all().await?;
        Ok(())
    }

    async fn receive_blobs(
        &self,
        manifest: &Manifest,
        transfer: &Transfer,
        file: &mut tokio::fs::File,
    ) -> Result<()> {
        let connection = self.connection().await?;
        let mut wire = network::open(&connection).await?;
        // Borrow the transfer for serialization; do not copy its bounded range list.
        #[derive(serde::Serialize)]
        struct Open<'a> {
            artifact_blobs: &'a Transfer,
        }
        network::send(
            &mut wire,
            &Open {
                artifact_blobs: transfer,
            },
        )
        .await?;
        match network::receive::<Response>(&mut wire).await? {
            Response::Ok => {}
            Response::Failure(message) => return Err(Error::Remote(message)),
            Response::Uncertain(message) => return Err(Error::Uncertain(message)),
            Response::EngineFailure(failure) => return Err(failure.into_error()),
            Response::RemoteFailure(failure) => return Err(failure.into_error()),
            _ => return Err(invalid("expected blob acknowledgement")),
        }
        let hashes = transfer.hashes();
        let request = GetRequest::all(Hash::new(&hashes));
        let (writer, reader) = wire.blob_streams()?;
        let next = AtConnected::new(
            tokio::time::Instant::now(),
            &mut *reader,
            &mut *writer,
            request,
            Default::default(),
        )
        .next()
        .await
        .map_err(blob_error)?;
        // AtConnected drops its borrowed writer, not the QUIC stream itself.
        writer.finish().map_err(blob_error)?;
        let ConnectedNext::StartRoot(root) = next else {
            return Err(invalid("expected blob hash sequence"));
        };
        let (content, size) = root.next().next().await.map_err(blob_error)?;
        if size != hashes.len() as u64 {
            return Err(invalid("blob hash sequence size mismatch"));
        }
        let (mut end, received) = content.concatenate_into_vec().await.map_err(blob_error)?;
        if received != hashes {
            return Err(invalid("blob hash sequence mismatch"));
        }
        for (index, wanted) in transfer.ranges.iter().enumerate() {
            let EndBlobNext::MoreChildren(child) = end.next() else {
                return Err(invalid("missing blob child"));
            };
            if child.offset() != index as u64 + 1 {
                return Err(invalid("blob child offset mismatch"));
            }
            let (content, size) = child
                .next(Hash::from(wanted.hash.0))
                .next()
                .await
                .map_err(blob_error)?;
            if size != transfer.length(wanted.offset) as u64 {
                return Err(invalid("blob range size mismatch"));
            }
            let (next, bytes) = content.concatenate_into_vec().await.map_err(blob_error)?;
            let range = Range {
                id: transfer.id,
                offset: wanted.offset,
                bytes,
            };
            manifest.verify_range(&range)?;
            file.seek(SeekFrom::Start(wanted.offset)).await?;
            file.write_all(&range.bytes).await?;
            end = next;
        }
        // GetRequest::all has an open-ended child list. Stop exactly at our plan,
        // then require a clean EOF so a reset cannot masquerade as completion.
        match end.next() {
            EndBlobNext::MoreChildren(child) => {
                child.finish().next().await.map_err(blob_error)?;
            }
            EndBlobNext::Closing(closing) => {
                closing.next().await.map_err(blob_error)?;
            }
        }
        if reader.read_chunk(1).await.map_err(blob_error)?.is_some() {
            return Err(invalid("unexpected trailing blob data"));
        }
        Ok(())
    }
}

fn blob_error(error: impl std::fmt::Display) -> Error {
    Error::Invalid(format!("blob transfer failed: {error}"))
}
