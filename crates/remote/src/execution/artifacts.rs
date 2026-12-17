use super::*;
use crate::artifact::{Id, destination, digest};
use std::io::SeekFrom;
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

/// Immutable task artifact identity and hashes of consecutive 64 KiB ranges.
/// A digest is not a capability; every read still requires the current grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactManifest {
    pub task: Uuid,
    pub artifact: Artifact,
    pub chunks: Vec<Id>,
}

impl ArtifactManifest {
    pub fn validate(&self) -> Result<()> {
        if !policy::identifier(&self.artifact.name)
            || self.artifact.size > MAX_ARTIFACT_SIZE
            || self.chunks.len() as u64 != self.artifact.size.div_ceil(ARTIFACT_CHUNK as u64)
            || (self.artifact.size == 0 && self.artifact.digest != digest(&[]))
        {
            return Err(invalid("invalid execution artifact manifest bounds"));
        }
        Ok(())
    }

    pub fn verify_range(&self, range: &ArtifactRange) -> Result<()> {
        self.validate()?;
        if range.artifact != self.artifact
            || range.offset >= self.artifact.size
            || range.offset % ARTIFACT_CHUNK as u64 != 0
        {
            return Err(invalid(
                "execution artifact range identity or offset mismatch",
            ));
        }
        let length = (self.artifact.size - range.offset).min(ARTIFACT_CHUNK as u64) as usize;
        if range.bytes.len() != length
            || digest(&range.bytes) != self.chunks[(range.offset / ARTIFACT_CHUNK as u64) as usize]
        {
            return Err(invalid("execution artifact range failed verification"));
        }
        Ok(())
    }
}

impl Client {
    /// Resume an immutable task artifact into an exclusive read/write file.
    /// Errors preserve partial bytes. Only success permits consuming the file.
    /// Cancellation and the deadline stop network work; pending local file I/O
    /// finishes before return, so another explicit resume can safely use the file.
    pub async fn download_artifact(
        &self,
        manifest: &ArtifactManifest,
        file: &mut std::fs::File,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<()> {
        manifest.validate()?;
        let mut file = destination(file).await?;
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(invalid("execution artifact download cancelled")),
            _ = tokio::time::sleep_until(deadline) => Err(Error::Disconnected("execution artifact download deadline".into())),
            result = self.resume_artifact(manifest, &mut file) => result,
        };
        // Tokio file writes can outlive a dropped future. Settle them before the
        // caller can reuse this exclusive file handle after cancellation.
        file.flush().await?;
        result
    }

    async fn resume_artifact(
        &self,
        manifest: &ArtifactManifest,
        file: &mut tokio::fs::File,
    ) -> Result<()> {
        self.check_artifact(manifest).await?;
        let existing = file.metadata().await?.len();
        let mut buffer = vec![0; manifest.artifact.size.min(ARTIFACT_CHUNK as u64) as usize];
        let mut content = blake3::Hasher::new();
        for (index, expected) in manifest.chunks.iter().enumerate() {
            let offset = index as u64 * ARTIFACT_CHUNK as u64;
            let length = (manifest.artifact.size - offset).min(ARTIFACT_CHUNK as u64) as usize;
            let bytes = &mut buffer[..length];
            let valid = if existing >= offset + length as u64 {
                file.seek(SeekFrom::Start(offset)).await?;
                file.read_exact(bytes).await?;
                digest(bytes) == *expected
            } else {
                false
            };
            if !valid {
                let range = self
                    .artifact(manifest.task, &manifest.artifact.name, offset)
                    .await?;
                manifest.verify_range(&range)?;
                file.seek(SeekFrom::Start(offset)).await?;
                file.write_all(&range.bytes).await?;
                file.flush().await?;
                file.seek(SeekFrom::Start(offset)).await?;
                file.read_exact(bytes).await?;
            }
            content.update(bytes);
        }
        if Id(*content.finalize().as_bytes()) != manifest.artifact.digest {
            return Err(invalid("execution artifact content failed verification"));
        }
        // A fully cached file must not bypass current ownership, retention, or
        // permission checks. Recheck after local verification as well.
        self.check_artifact(manifest).await?;
        file.set_len(manifest.artifact.size).await?;
        file.sync_all().await?;
        Ok(())
    }

    async fn check_artifact(&self, manifest: &ArtifactManifest) -> Result<()> {
        if self
            .artifact_manifest(manifest.task, &manifest.artifact.name)
            .await?
            != *manifest
        {
            return Err(invalid("execution artifact manifest changed"));
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests;
