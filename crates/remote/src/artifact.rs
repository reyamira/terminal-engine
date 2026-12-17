//! Immutable, history-authorized session exports.
//!
//! Checkpoints use the native persistence format. Recordings use native recording
//! JSON and seal capture on the first export, without stopping the process.
//! Capture requires explicit host consent through `Host::with_recording`.
//! Command document capture through `Launch.history` does not enable recording.
//! Both formats must only be restored from trusted peers. Output can contain
//! echoed secrets; raw input is never recorded. Exports remain available until
//! the host's bounded cache evicts them or the host stops.
use crate::{CHUNK, Client, Error, Request, Response, Result, SessionId};
use serde::{Deserialize, Serialize};
use std::io::SeekFrom;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// Maximum serialized size of one export.
pub const MAX_SIZE: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Checkpoint,
    Recording,
}

/// BLAKE3 content identity, not an authorization token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Id(pub [u8; 32]);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub session: SessionId,
    pub kind: Kind,
    pub id: Id,
    pub size: u64,
    /// Hashes of consecutive CHUNK-byte ranges; the final range may be shorter.
    pub chunks: Vec<Id>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    pub id: Id,
    pub offset: u64,
    #[serde(with = "crate::protocol::binary")]
    pub bytes: Vec<u8>,
}

impl Manifest {
    /// Validate bounds before allocating buffers or accepting range data.
    pub fn validate(&self) -> Result<()> {
        if self.size == 0
            || self.size > MAX_SIZE
            || self.chunks.len() as u64 != self.size.div_ceil(CHUNK as u64)
        {
            return Err(invalid("invalid artifact manifest bounds"));
        }
        Ok(())
    }

    pub fn verify_range(&self, range: &Range) -> Result<()> {
        self.validate()?;
        if range.id != self.id || range.offset >= self.size || range.offset % CHUNK as u64 != 0 {
            return Err(invalid("artifact range identity or offset mismatch"));
        }
        let length = (self.size - range.offset).min(CHUNK as u64) as usize;
        let index = (range.offset / CHUNK as u64) as usize;
        if range.bytes.len() != length || digest(&range.bytes) != self.chunks[index] {
            return Err(invalid("artifact range failed verification"));
        }
        Ok(())
    }

    pub fn verify(&self, bytes: &[u8]) -> Result<()> {
        self.validate()?;
        if bytes.len() as u64 != self.size || digest(bytes) != self.id {
            return Err(invalid("artifact content failed verification"));
        }
        for (bytes, hash) in bytes.chunks(CHUNK).zip(&self.chunks) {
            if digest(bytes) != *hash {
                return Err(invalid("artifact manifest failed verification"));
            }
        }
        Ok(())
    }

    pub(crate) fn request_range(&self, session: Option<SessionId>, offset: u64) -> Result<Request> {
        if session.is_some_and(|session| self.session != session) {
            return Err(invalid("artifact belongs to another session"));
        }
        self.validate()?;
        if offset >= self.size || offset % CHUNK as u64 != 0 {
            return Err(invalid("artifact offset must name an aligned range"));
        }
        Ok(Request::Artifact {
            id: self.id,
            offset,
        })
    }

    pub(crate) fn verified_range(&self, response: Response) -> Result<Range> {
        let Response::Artifact(range) = response else {
            return Err(crate::validation::unexpected());
        };
        self.verify_range(&range)?;
        Ok(range)
    }
}

#[cfg(feature = "device")]
impl crate::device::DeviceClient {
    /// Export one history-authorized session through an approved local app.
    pub async fn artifact_export(
        &self,
        host: crate::EndpointId,
        session: SessionId,
        kind: Kind,
    ) -> Result<Manifest> {
        match self
            .remote(host, Some(session), Request::Export { kind })
            .await?
        {
            Response::Export(manifest) => Ok(manifest),
            _ => Err(crate::validation::unexpected()),
        }
    }

    /// Fetch one verified chunk. The manifest must belong to the selected session.
    pub async fn artifact_range(
        &self,
        host: crate::EndpointId,
        session: SessionId,
        manifest: &Manifest,
        offset: u64,
    ) -> Result<Range> {
        let request = manifest.request_range(Some(session), offset)?;
        manifest.verified_range(self.remote(host, Some(session), request).await?)
    }
}

impl Client {
    /// Export the attached session. Recording exports seal the opted-in capture.
    /// Save the manifest to resume the same immutable export after reconnecting.
    pub async fn artifact_export(&self, kind: Kind) -> Result<Manifest> {
        match self.call(Request::Export { kind }).await? {
            Response::Export(manifest) => Ok(manifest),
            _ => Err(crate::validation::unexpected()),
        }
    }

    /// Fetch and verify one aligned range of an existing export.
    pub async fn artifact_range(&self, manifest: &Manifest, offset: u64) -> Result<Range> {
        manifest.verified_range(self.call(manifest.request_range(None, offset)?).await?)
    }

    /// Resume into an exclusive, read/write regular file without append mode.
    /// Corrupt or incomplete ranges are fetched again. Errors preserve the partial
    /// file for another call with the same manifest. Do not share its file handle
    /// with another task. Success verifies the complete content and syncs the file.
    pub async fn download_artifact(
        &self,
        manifest: &Manifest,
        file: &mut std::fs::File,
    ) -> Result<()> {
        manifest.validate()?;
        let mut file = destination(file).await?;
        let existing = file.metadata().await?.len();
        let mut buffer = vec![0; CHUNK];
        let mut content = blake3::Hasher::new();
        for (index, expected) in manifest.chunks.iter().enumerate() {
            let offset = index as u64 * CHUNK as u64;
            let length = (manifest.size - offset).min(CHUNK as u64) as usize;
            let bytes = &mut buffer[..length];
            let valid = if existing >= offset + length as u64 {
                file.seek(SeekFrom::Start(offset)).await?;
                file.read_exact(bytes).await?;
                digest(bytes) == *expected
            } else {
                false
            };
            if !valid {
                let range = self.artifact_range(manifest, offset).await?;
                file.seek(SeekFrom::Start(offset)).await?;
                file.write_all(&range.bytes).await?;
                // Hash the stored bytes, not the network buffer. The seek also
                // waits for the pending file write before reading this range.
                file.flush().await?;
                file.seek(SeekFrom::Start(offset)).await?;
                file.read_exact(bytes).await?;
            }
            content.update(bytes);
        }
        if Id(*content.finalize().as_bytes()) != manifest.id {
            return Err(invalid("artifact content failed verification"));
        }
        file.set_len(manifest.size).await?;
        file.sync_all().await?;
        Ok(())
    }
}

pub(crate) async fn destination(file: &std::fs::File) -> Result<tokio::fs::File> {
    use rustix::fs::{OFlags, fcntl_getfl};
    let flags = fcntl_getfl(file).map_err(std::io::Error::from)?;
    if flags & (OFlags::RWMODE | OFlags::APPEND) != OFlags::RDWR {
        return Err(invalid(
            "artifact destination must allow reads and in-place writes",
        ));
    }
    let file = tokio::fs::File::from_std(file.try_clone()?);
    if !file.metadata().await?.is_file() {
        return Err(invalid("artifact destination must be a regular file"));
    }
    Ok(file)
}

pub(crate) fn digest(bytes: &[u8]) -> Id {
    Id(*blake3::hash(bytes).as_bytes())
}
fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

#[cfg(test)]
mod tests;
