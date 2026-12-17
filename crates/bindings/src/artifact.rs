//! Canonical immutable exports. Payloads remain sensitive and require existing history grants.
use crate::{RemoteError, remote::invalid};
use std::sync::Arc;
pub use terminal_engine_remote::artifact::Kind as ArtifactKind;

#[uniffi::remote(Enum)]
pub enum ArtifactKind {
    Checkpoint,
    Recording,
}

/// Validated native manifest. A content hash identifies bytes, not permission or trust.
/// Retain this object or its JSON to resume an immutable export after reconnecting.
#[derive(uniffi::Object)]
pub struct ArtifactManifest {
    pub(crate) native: terminal_engine_remote::artifact::Manifest,
}

#[uniffi::export]
impl ArtifactManifest {
    /// Parse and validate a saved native manifest, never checkpoint or recording payloads.
    #[uniffi::constructor]
    pub fn from_json(json: String) -> Result<Arc<Self>, RemoteError> {
        let native: terminal_engine_remote::artifact::Manifest =
            serde_json::from_str(&json).map_err(invalid)?;
        native.validate().map_err(invalid)?;
        Ok(Arc::new(Self { native }))
    }

    pub fn to_json(&self) -> Result<String, RemoteError> {
        serde_json::to_string(&self.native).map_err(crate::remote::failed)
    }

    pub fn session_id(&self) -> String {
        self.native.session.to_string()
    }

    pub fn kind(&self) -> ArtifactKind {
        self.native.kind
    }

    pub fn size(&self) -> u64 {
        self.native.size
    }

    /// BLAKE3 digest of the complete immutable export, exactly 32 bytes.
    pub fn content_id(&self) -> Vec<u8> {
        self.native.id.0.to_vec()
    }
}
