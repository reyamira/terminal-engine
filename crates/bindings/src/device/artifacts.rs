use super::*;
use crate::{ArtifactKind, ArtifactManifest};

#[uniffi::export]
impl DeviceClient {
    /// Freeze an immutable native export under the application's existing history grant.
    /// Recording export seals opted-in capture. Neither operation grants writer authority.
    pub fn export_artifact(
        &self,
        session: DeviceSession,
        kind: ArtifactKind,
    ) -> Result<Arc<ArtifactManifest>> {
        let (host, session) = session.native()?;
        self.owner.run(move |state| async move {
            let native = state
                .client
                .artifact_export(host, session, kind)
                .await
                .map_err(remote)?;
            Ok(Arc::new(ArtifactManifest { native }))
        })
    }

    /// Fetch a native-verified immutable range, never terminal input.
    /// The manifest must belong to this session. Invalid offsets submit no request.
    pub fn artifact_range(
        &self,
        session: DeviceSession,
        manifest: Arc<ArtifactManifest>,
        offset: u64,
    ) -> Result<Vec<u8>> {
        let (host, session) = session.native()?;
        self.owner.run(move |state| async move {
            Ok(state
                .client
                .artifact_range(host, session, &manifest.native, offset)
                .await
                .map_err(remote)?
                .bytes)
        })
    }
}
