use super::*;
use crate::{ArtifactKind, ArtifactManifest};

#[uniffi::export]
impl RemoteClient {
    /// Freeze an immutable native export under the existing history grant.
    /// Recording export seals capture. Native payloads require a trusted source.
    pub fn export_artifact(&self, kind: ArtifactKind) -> Result<Arc<ArtifactManifest>> {
        self.run(move |client, _| async move {
            let native = client.artifact_export(kind).await.map_err(remote)?;
            Ok(Arc::new(ArtifactManifest { native }))
        })
    }

    /// Fetch one native-verified aligned range. Invalid offsets submit no request.
    /// A failed range can be fetched again; immutable ranges never submit terminal input.
    pub fn artifact_range(&self, manifest: Arc<ArtifactManifest>, offset: u64) -> Result<Vec<u8>> {
        self.run(move |client, _| async move {
            Ok(client
                .artifact_range(&manifest.native, offset)
                .await
                .map_err(remote)?
                .bytes)
        })
    }

    /// Resume a verified native export into an application-owned regular file.
    /// Keep the path private and unused by other writers. Errors preserve partial data.
    pub fn download_artifact(
        &self,
        manifest: Arc<ArtifactManifest>,
        destination: String,
    ) -> Result<()> {
        self.run(move |client, _| async move {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(destination)
                .map_err(failed)?;
            client
                .download_artifact(&manifest.native, &mut file)
                .await
                .map_err(remote)
        })
    }
}
