use crate::Session;

use super::{
    Checkpoint, CheckpointDescriptor, CheckpointEncoding, EnvelopeMetadata, Error, ErrorKind,
    Metadata, Options, RecoveredSnapshot, Result, SnapshotNativeCompatibility, check_limit,
    envelope, hash,
};

impl Checkpoint {
    /// Native capture may allocate before checking the serialized size limit.
    /// Pass only a successfully stored base if this checkpoint will be incremental.
    pub fn capture(
        session: &mut Session,
        metadata: Metadata,
        base: Option<&RecoveredSnapshot>,
        options: &Options,
    ) -> Result<Self> {
        if metadata.source_session_id != session.id() {
            return Err(Error::new(
                ErrorKind::InvalidEnvelope,
                "metadata belongs to another session",
            ));
        }
        let snapshot = session
            .snapshot()
            .map_err(|e| Error::new(ErrorKind::NativeSnapshot, e.to_string()))?;
        let continuation = session
            .checkpoint_continuation()
            .map_err(|e| Error::new(ErrorKind::InvalidEnvelope, e.to_string()))?;
        Self::encode_with_continuation(&snapshot, Some(continuation), metadata, base, options)
    }

    /// Wrap a trusted native snapshot. Native validity is checked when restoring it.
    pub fn encode(
        snapshot: &[u8],
        metadata: Metadata,
        base: Option<&RecoveredSnapshot>,
        options: &Options,
    ) -> Result<Self> {
        Self::encode_with_continuation(snapshot, None, metadata, base, options)
    }

    /// Wrap native bytes and their matching continuation. Opaque replay state remains host-owned.
    pub fn encode_with_continuation(
        snapshot: &[u8],
        continuation: Option<crate::CheckpointContinuation>,
        metadata: Metadata,
        base: Option<&RecoveredSnapshot>,
        options: &Options,
    ) -> Result<Self> {
        if let Some(continuation) = &continuation {
            continuation
                .validate()
                .map_err(|e| Error::new(ErrorKind::InvalidEnvelope, e.to_string()))?;
        }
        check_limit(
            snapshot.len(),
            options.limits.max_snapshot_bytes,
            "snapshot",
        )?;
        if snapshot.is_empty() {
            return Err(Error::new(ErrorKind::NativeSnapshot, "snapshot is empty"));
        }
        let native = SnapshotNativeCompatibility::current()?;
        let mut encoding = CheckpointEncoding::Full;
        let mut depth = 0;
        let mut payload = snapshot;
        if let Some(base) = base.filter(|base| {
            base.metadata.source_session_id == metadata.source_session_id
                && base.native == native
                && base.descriptor.depth
                    < options
                        .max_incremental_depth
                        .min(options.limits.max_chain_depth)
        }) {
            let prefix = snapshot
                .iter()
                .zip(&base.snapshot)
                .take_while(|(a, b)| a == b)
                .count();
            let suffix = snapshot[prefix..]
                .iter()
                .rev()
                .zip(base.snapshot[prefix..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            if prefix + suffix > 0 {
                encoding = CheckpointEncoding::Incremental {
                    base: base.descriptor.digest,
                    prefix,
                    suffix,
                };
                depth = base.descriptor.depth + 1;
                payload = &snapshot[prefix..snapshot.len() - suffix];
            }
        }
        let header = EnvelopeMetadata {
            native,
            session: metadata,
            compression: options.compression,
            encoding,
            depth,
            snapshot_digest: hash(snapshot),
            continuation,
        };
        envelope::encode(header, payload, snapshot.len(), &options.limits)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
    pub fn descriptor(&self) -> &CheckpointDescriptor {
        &self.descriptor
    }
}
