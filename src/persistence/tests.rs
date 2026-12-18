use super::envelope::parse_envelope;
use super::*;
use crate::SessionOptions;

fn metadata() -> Metadata {
    Metadata {
        source_session_id: SessionId(uuid::Uuid::new_v4()),
        captured_at_unix_ms: 100,
        title: "build".into(),
        cwd: Some("/work".into()),
        source_kind: "attached".into(),
        exit_code: None,
        labels: BTreeMap::from([("workspace".into(), "example".into())]),
    }
}

fn rewrite_envelope(
    bytes: &[u8],
    change: impl FnOnce(&mut EnvelopeMetadata, &mut Vec<u8>, &mut usize),
) -> Vec<u8> {
    let parsed = parse_envelope(bytes, &Limits::default()).unwrap();
    let mut header = parsed.header;
    let mut payload = parsed.payload.to_vec();
    let mut snapshot_len = parsed.snapshot_len;
    change(&mut header, &mut payload, &mut snapshot_len);
    let metadata = serde_json::to_vec(&header).unwrap();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&VERSION.to_le_bytes());
    bytes.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&(snapshot_len as u64).to_le_bytes());
    bytes.extend_from_slice(&metadata);
    bytes.extend_from_slice(&payload);
    bytes.extend_from_slice(&hash(&bytes));
    bytes
}

#[test]
fn native_roundtrip_preserves_continuation_and_uses_current_policy() {
    for compression in [Compression::None, Compression::Zlib] {
        let mut source = Session::replay(SessionOptions {
            columns: 24,
            rows: 3,
            clipboard_read: true,
            clipboard_write: true,
            ..SessionOptions::default()
        })
        .unwrap();
        source.feed(b"hello\x1b[3").unwrap();
        let mut metadata = Metadata::capture(&source, 1234);
        metadata.labels.insert("workspace".into(), "local".into());
        let checkpoint = Checkpoint::capture(
            &mut source,
            metadata.clone(),
            None,
            &Options {
                compression,
                ..Options::default()
            },
        )
        .unwrap();
        let recovered =
            RecoveredSnapshot::decode(checkpoint.as_bytes(), None, &Limits::default()).unwrap();
        assert_eq!(recovered.metadata(), &metadata);
        assert_eq!(recovered.descriptor(), checkpoint.descriptor());
        let mut restored = recovered.restore(SessionOptions::default()).unwrap();
        assert_eq!(restored.mode(), crate::SessionMode::Replay);
        assert_ne!(restored.id(), source.id());
        assert_eq!((restored.info().columns, restored.info().rows), (24, 3));
        assert!(!restored.clipboard_read_enabled());
        assert!(!restored.clipboard_write_enabled());
        restored.feed(b"1m red").unwrap();
        let text = restored.screen_text().unwrap();
        assert!(text.contains("hello red"), "{text:?}");
        assert!(!text.contains("1m"));
    }
}

#[test]
fn incremental_checkpoints_require_the_exact_base_and_periodically_rebase() {
    let metadata = metadata();
    let options = Options {
        max_incremental_depth: 1,
        ..Options::default()
    };
    let first = Checkpoint::encode(&[b'a'; 4096], metadata.clone(), None, &options).unwrap();
    let base = RecoveredSnapshot::decode(first.as_bytes(), None, &options.limits).unwrap();
    let mut changed = [b'a'; 4096];
    changed[2048] = b'b';
    let second = Checkpoint::encode(&changed, metadata.clone(), Some(&base), &options).unwrap();
    assert_eq!(second.descriptor().base, Some(first.descriptor().digest));
    assert_eq!(second.descriptor().depth, 1);
    assert_eq!(
        RecoveredSnapshot::decode(second.as_bytes(), None, &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::MissingBase
    );
    let recovered =
        RecoveredSnapshot::decode(second.as_bytes(), Some(&base), &options.limits).unwrap();
    assert_eq!(recovered.native_snapshot(), changed);
    let third = Checkpoint::encode(&changed, metadata, Some(&recovered), &options).unwrap();
    assert_eq!(third.descriptor().base, None);
    assert_eq!(third.descriptor().depth, 0);
    assert_eq!(
        RecoveredSnapshot::decode(third.as_bytes(), None, &options.limits)
            .unwrap()
            .native_snapshot(),
        changed
    );

    let invalid = rewrite_envelope(second.as_bytes(), |header, _, _| {
        if let CheckpointEncoding::Incremental { prefix, .. } = &mut header.encoding {
            *prefix = usize::MAX;
        }
    });
    assert_eq!(
        RecoveredSnapshot::decode(&invalid, Some(&base), &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::InvalidDelta
    );
}

#[test]
fn corruption_versions_and_native_mismatch_fail_before_restore() {
    let options = Options::default();
    let checkpoint = Checkpoint::encode(b"native snapshot", metadata(), None, &options).unwrap();
    let mut corrupt = checkpoint.as_bytes().to_vec();
    corrupt[PREFIX_LEN + 2] ^= 1;
    assert_eq!(
        RecoveredSnapshot::decode(&corrupt, None, &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::Integrity
    );
    let mut version = checkpoint.as_bytes().to_vec();
    version[8..10].copy_from_slice(&(VERSION + 1).to_le_bytes());
    assert_eq!(
        RecoveredSnapshot::decode(&version, None, &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedVersion
    );
    let mismatch = rewrite_envelope(checkpoint.as_bytes(), |header, _, _| {
        header.native.build.push(42)
    });
    assert_eq!(
        RecoveredSnapshot::decode(&mismatch, None, &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::IncompatibleNative
    );
    let altered_snapshot = rewrite_envelope(checkpoint.as_bytes(), |header, _, _| {
        header.snapshot_digest[0] ^= 1
    });
    assert_eq!(
        RecoveredSnapshot::decode(&altered_snapshot, None, &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::Integrity
    );
    for bytes in [
        &checkpoint.as_bytes()[..12],
        &checkpoint.as_bytes()[..checkpoint.as_bytes().len() - 1],
    ] {
        assert_eq!(
            RecoveredSnapshot::decode(bytes, None, &options.limits)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidEnvelope
        );
    }
}

#[test]
fn decompression_and_envelope_limits_reject_expansion_truncation_and_trailing_data() {
    let options = Options::default();
    let checkpoint = Checkpoint::encode(&[b'a'; 32 * 1024], metadata(), None, &options).unwrap();
    let expansion = rewrite_envelope(checkpoint.as_bytes(), |_, _, length| *length = 1);
    assert_eq!(
        RecoveredSnapshot::decode(&expansion, None, &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::LimitExceeded
    );
    let truncated = rewrite_envelope(checkpoint.as_bytes(), |_, payload, _| {
        payload.truncate(payload.len() - 1);
    });
    assert_eq!(
        RecoveredSnapshot::decode(&truncated, None, &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::Compression
    );
    let trailing = rewrite_envelope(checkpoint.as_bytes(), |_, payload, _| {
        payload.extend_from_slice(b"trailing")
    });
    assert_eq!(
        RecoveredSnapshot::decode(&trailing, None, &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::Compression
    );
    let invalid_raw = rewrite_envelope(checkpoint.as_bytes(), |header, payload, length| {
        header.compression = Compression::None;
        payload.clear();
        *length = usize::MAX;
    });
    let limits = Limits {
        max_snapshot_bytes: usize::MAX,
        ..options.limits.clone()
    };
    assert_eq!(
        RecoveredSnapshot::decode(&invalid_raw, None, &limits)
            .unwrap_err()
            .kind,
        ErrorKind::InvalidEnvelope
    );
    let depth = rewrite_envelope(checkpoint.as_bytes(), |header, _, _| {
        header.depth = u32::MAX
    });
    assert_eq!(
        RecoveredSnapshot::decode(&depth, None, &options.limits)
            .unwrap_err()
            .kind,
        ErrorKind::LimitExceeded
    );
    for limits in [
        Limits {
            max_envelope_bytes: checkpoint.as_bytes().len() - 1,
            ..options.limits.clone()
        },
        Limits {
            max_metadata_bytes: 1,
            ..options.limits.clone()
        },
        Limits {
            max_snapshot_bytes: 1,
            ..options.limits.clone()
        },
    ] {
        assert_eq!(
            RecoveredSnapshot::decode(checkpoint.as_bytes(), None, &limits)
                .unwrap_err()
                .kind,
            ErrorKind::LimitExceeded
        );
    }
    for limits in [
        Limits {
            max_envelope_bytes: 1,
            ..options.limits.clone()
        },
        Limits {
            max_metadata_bytes: 1,
            ..options.limits.clone()
        },
    ] {
        let tiny = Options {
            limits,
            ..options.clone()
        };
        assert_eq!(
            Checkpoint::encode(b"snapshot", metadata(), None, &tiny)
                .unwrap_err()
                .kind,
            ErrorKind::LimitExceeded
        );
    }
}

#[test]
fn recovery_keeps_last_good_checkpoint_and_reports_broken_chains_and_budgets() {
    let metadata = metadata();
    let options = Options::default();
    let first = Checkpoint::encode(b"snapshot one", metadata.clone(), None, &options).unwrap();
    let base = RecoveredSnapshot::decode(first.as_bytes(), None, &options.limits).unwrap();
    let second =
        Checkpoint::encode(b"snapshot two", metadata.clone(), Some(&base), &options).unwrap();
    let second_base =
        RecoveredSnapshot::decode(second.as_bytes(), Some(&base), &options.limits).unwrap();
    let third =
        Checkpoint::encode(b"snapshot end", metadata, Some(&second_base), &options).unwrap();
    let mut corrupt = second.as_bytes().to_vec();
    *corrupt.last_mut().unwrap() ^= 1;
    let report = recover(
        [first.as_bytes(), &corrupt, third.as_bytes()],
        &options.limits,
    );
    assert_eq!(report.snapshot.unwrap().native_snapshot(), b"snapshot one");
    assert_eq!(
        report
            .diagnostics
            .iter()
            .map(|d| d.error.kind)
            .collect::<Vec<_>>(),
        [ErrorKind::Integrity, ErrorKind::MissingBase]
    );
    let report = recover(
        [first.as_bytes(), second.as_bytes(), third.as_bytes()],
        &options.limits,
    );
    assert!(report.diagnostics.is_empty());
    assert_eq!(report.snapshot.unwrap().native_snapshot(), b"snapshot end");
    let limits = Limits {
        max_recovery_candidates: 1,
        ..options.limits.clone()
    };
    let report = recover([first.as_bytes(), second.as_bytes()], &limits);
    assert_eq!(report.candidates_examined, 1);
    assert_eq!(report.diagnostics[0].error.kind, ErrorKind::LimitExceeded);
    let limits = Limits {
        max_recovery_bytes: 12,
        ..options.limits
    };
    let report = recover([first.as_bytes(), second.as_bytes()], &limits);
    assert_eq!(report.snapshot.unwrap().native_snapshot(), b"snapshot one");
    assert_eq!(report.diagnostics[0].error.kind, ErrorKind::LimitExceeded);
}

#[test]
fn retention_preserves_dependency_closure_and_honors_hard_budgets() {
    let mut metadata = metadata();
    metadata.captured_at_unix_ms = 1;
    let options = Options::default();
    let first = Checkpoint::encode(b"snapshot one", metadata.clone(), None, &options).unwrap();
    let base = RecoveredSnapshot::decode(first.as_bytes(), None, &options.limits).unwrap();
    metadata.captured_at_unix_ms = 100;
    let second = Checkpoint::encode(b"snapshot two", metadata, Some(&base), &options).unwrap();
    let catalog = [first.descriptor().clone(), second.descriptor().clone()];
    let policy = Retention {
        max_checkpoints: 2,
        max_encoded_bytes: u64::MAX,
        max_age_ms: Some(10),
    };
    let plan = policy.plan(&catalog, 100).unwrap();
    assert_eq!(plan.keep, [catalog[0].digest, catalog[1].digest]);
    assert!(plan.remove.is_empty());
    let policy = Retention {
        max_checkpoints: 1,
        max_age_ms: None,
        ..policy
    };
    let plan = policy.plan(&catalog, 100).unwrap();
    assert_eq!(plan.keep, [catalog[0].digest]);
    assert_eq!(plan.remove, [catalog[1].digest]);
    let policy = Retention {
        max_encoded_bytes: 0,
        ..policy
    };
    assert!(policy.plan(&catalog, 100).unwrap().keep.is_empty());
    assert_eq!(
        Retention::default()
            .plan(&catalog[1..], 100)
            .unwrap()
            .remove,
        [catalog[1].digest]
    );
}

#[test]
fn extension_continuation_and_opaque_host_state_roundtrip_without_live_claims() {
    let mut source = Session::replay(SessionOptions::default()).unwrap();
    source
        .feed(b"\x1b]3008;start=prior;type=remote\x07")
        .unwrap();
    source.feed(b"\x1b]26;CodeAgent=codex\x1b").unwrap();
    let continuation = source
        .checkpoint_continuation()
        .unwrap()
        .with_replay_state(b"host-offset-17".to_vec())
        .unwrap();
    let checkpoint = Checkpoint::encode_with_continuation(
        &source.snapshot().unwrap(),
        Some(continuation.clone()),
        Metadata::capture(&source, 0),
        None,
        &Options::default(),
    )
    .unwrap();
    let recovered =
        RecoveredSnapshot::decode(checkpoint.as_bytes(), None, &Limits::default()).unwrap();
    let state = recovered.continuation().unwrap();
    assert_eq!(state.replay_state(), b"host-offset-17");
    assert_eq!(state.applied_bytes(), continuation.applied_bytes());
    let mut restored = recovered.restore(SessionOptions::default()).unwrap();
    assert!(restored.intelligence().contexts.is_empty());
    assert!(restored.intelligence().agent.is_none());
    restored.feed(b"\\").unwrap();
    assert_eq!(restored.intelligence().agent.unwrap().code_agent, "codex");
}

#[test]
fn replay_metadata_limits_apply_independently_at_capture_encode_and_decode() {
    let mut source = Session::replay(SessionOptions::default()).unwrap();
    let max_replay_state_bytes = 16 * 1024 + 1;
    let mut options = Options::default();
    options.limits.continuation.max_replay_state_bytes = max_replay_state_bytes;
    options.limits.max_metadata_bytes = 128 * 1024;
    let metadata = Metadata::capture(&source, 0);
    let checkpoint = Checkpoint::capture_with_replay_state(
        &mut source,
        vec![7; max_replay_state_bytes],
        metadata,
        None,
        &options,
    )
    .unwrap();
    assert!(RecoveredSnapshot::decode(checkpoint.as_bytes(), None, &Limits::default()).is_err());
    let recovered =
        RecoveredSnapshot::decode(checkpoint.as_bytes(), None, &options.limits).unwrap();
    let continuation = recovered.continuation().unwrap();
    assert_eq!(continuation.replay_state(), vec![7; max_replay_state_bytes]);
    assert_eq!(continuation.limits(), options.limits.continuation);
    assert!(recovered.restore(SessionOptions::default()).is_ok());
    assert!(
        recover([checkpoint.as_bytes()], &options.limits)
            .snapshot
            .is_some()
    );
    assert!(
        recover([checkpoint.as_bytes()], &Limits::default())
            .snapshot
            .is_none()
    );
    let default_options = Options::default();
    assert_eq!(
        Checkpoint::encode_with_continuation(
            recovered.native_snapshot(),
            Some(continuation.clone()),
            Metadata::capture(&source, 0),
            None,
            &default_options,
        )
        .unwrap_err()
        .kind,
        ErrorKind::LimitExceeded,
    );
    let metadata = Metadata::capture(&source, 0);
    assert_eq!(
        Checkpoint::capture_with_replay_state(
            &mut source,
            vec![0; max_replay_state_bytes + 1],
            metadata,
            None,
            &options,
        )
        .unwrap_err()
        .kind,
        ErrorKind::LimitExceeded,
    );
    let limits = Limits {
        max_metadata_bytes: 1,
        ..options.limits.clone()
    };
    assert_eq!(
        RecoveredSnapshot::decode(checkpoint.as_bytes(), None, &limits)
            .unwrap_err()
            .kind,
        ErrorKind::LimitExceeded,
    );
}

#[test]
fn legacy_envelopes_without_continuation_remain_readable() {
    let checkpoint = Checkpoint::encode(
        b"legacy native bytes",
        metadata(),
        None,
        &Options::default(),
    )
    .unwrap();
    let mut bytes = checkpoint.into_bytes();
    bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
    let digest_start = bytes.len() - DIGEST_LEN;
    let digest = hash(&bytes[..digest_start]);
    bytes[digest_start..].copy_from_slice(&digest);
    let recovered = RecoveredSnapshot::decode(&bytes, None, &Limits::default()).unwrap();
    assert!(recovered.continuation().is_none());
    assert_eq!(recovered.native_snapshot(), b"legacy native bytes");
}
