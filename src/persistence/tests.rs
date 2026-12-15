use super::*;

fn metadata() -> SessionPersistenceMetadata {
    SessionPersistenceMetadata {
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
    let parsed = parse_envelope(bytes, &PersistenceLimits::default()).unwrap();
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
    for compression in [CheckpointCompression::None, CheckpointCompression::Zlib] {
        let mut source = Session::replay(SessionOptions {
            columns: 24,
            rows: 3,
            clipboard_read: true,
            clipboard_write: true,
            ..SessionOptions::default()
        })
        .unwrap();
        source.feed(b"hello\x1b[3").unwrap();
        let mut metadata = SessionPersistenceMetadata::capture(&source, 1234);
        metadata.labels.insert("workspace".into(), "local".into());
        let checkpoint = SessionCheckpoint::capture(
            &mut source,
            metadata.clone(),
            None,
            &PersistenceOptions {
                compression,
                ..PersistenceOptions::default()
            },
        )
        .unwrap();
        let recovered = RecoveredSessionSnapshot::decode(
            checkpoint.as_bytes(),
            None,
            &PersistenceLimits::default(),
        )
        .unwrap();
        assert_eq!(recovered.metadata(), &metadata);
        assert_eq!(recovered.descriptor(), checkpoint.descriptor());
        let mut restored = recovered.restore(SessionOptions::default()).unwrap();
        assert_eq!(restored.mode(), crate::SessionMode::Replay);
        assert_ne!(restored.id(), source.id());
        assert_eq!((restored.info().columns, restored.info().rows), (24, 3));
        assert!(!restored.clipboard_read_enabled());
        assert!(!restored.clipboard_write_enabled());
        restored.feed(b"1m red").unwrap();
        let text = restored.read("screen", "plain").unwrap();
        assert!(text.contains("hello red"), "{text:?}");
        assert!(!text.contains("1m"));
    }
}

#[test]
fn incremental_checkpoints_require_the_exact_base_and_periodically_rebase() {
    let metadata = metadata();
    let options = PersistenceOptions {
        max_incremental_depth: 1,
        ..PersistenceOptions::default()
    };
    let first = SessionCheckpoint::encode(&[b'a'; 4096], metadata.clone(), None, &options).unwrap();
    let base = RecoveredSessionSnapshot::decode(first.as_bytes(), None, &options.limits).unwrap();
    let mut changed = [b'a'; 4096];
    changed[2048] = b'b';
    let second =
        SessionCheckpoint::encode(&changed, metadata.clone(), Some(&base), &options).unwrap();
    assert_eq!(second.descriptor().base, Some(first.descriptor().digest));
    assert_eq!(second.descriptor().depth, 1);
    assert_eq!(
        RecoveredSessionSnapshot::decode(second.as_bytes(), None, &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::MissingBase
    );
    let recovered =
        RecoveredSessionSnapshot::decode(second.as_bytes(), Some(&base), &options.limits).unwrap();
    assert_eq!(recovered.native_snapshot(), changed);
    let third = SessionCheckpoint::encode(&changed, metadata, Some(&recovered), &options).unwrap();
    assert_eq!(third.descriptor().base, None);
    assert_eq!(third.descriptor().depth, 0);
    assert_eq!(
        RecoveredSessionSnapshot::decode(third.as_bytes(), None, &options.limits)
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
        RecoveredSessionSnapshot::decode(&invalid, Some(&base), &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::InvalidDelta
    );
}

#[test]
fn corruption_versions_and_native_mismatch_fail_before_restore() {
    let options = PersistenceOptions::default();
    let checkpoint =
        SessionCheckpoint::encode(b"native snapshot", metadata(), None, &options).unwrap();
    let mut corrupt = checkpoint.as_bytes().to_vec();
    corrupt[PREFIX_LEN + 2] ^= 1;
    assert_eq!(
        RecoveredSessionSnapshot::decode(&corrupt, None, &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::Integrity
    );
    let mut version = checkpoint.as_bytes().to_vec();
    version[8..10].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(
        RecoveredSessionSnapshot::decode(&version, None, &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::UnsupportedVersion
    );
    let mismatch = rewrite_envelope(checkpoint.as_bytes(), |header, _, _| {
        header.native.build.push(42)
    });
    assert_eq!(
        RecoveredSessionSnapshot::decode(&mismatch, None, &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::IncompatibleNative
    );
    let altered_snapshot = rewrite_envelope(checkpoint.as_bytes(), |header, _, _| {
        header.snapshot_digest[0] ^= 1
    });
    assert_eq!(
        RecoveredSessionSnapshot::decode(&altered_snapshot, None, &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::Integrity
    );
    for bytes in [
        &checkpoint.as_bytes()[..12],
        &checkpoint.as_bytes()[..checkpoint.as_bytes().len() - 1],
    ] {
        assert_eq!(
            RecoveredSessionSnapshot::decode(bytes, None, &options.limits)
                .unwrap_err()
                .kind,
            PersistenceErrorKind::InvalidEnvelope
        );
    }
}

#[test]
fn decompression_and_envelope_limits_reject_expansion_truncation_and_trailing_data() {
    let options = PersistenceOptions::default();
    let checkpoint =
        SessionCheckpoint::encode(&[b'a'; 32 * 1024], metadata(), None, &options).unwrap();
    let expansion = rewrite_envelope(checkpoint.as_bytes(), |_, _, length| *length = 1);
    assert_eq!(
        RecoveredSessionSnapshot::decode(&expansion, None, &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::LimitExceeded
    );
    let truncated = rewrite_envelope(checkpoint.as_bytes(), |_, payload, _| {
        payload.truncate(payload.len() - 1);
    });
    assert_eq!(
        RecoveredSessionSnapshot::decode(&truncated, None, &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::Compression
    );
    let trailing = rewrite_envelope(checkpoint.as_bytes(), |_, payload, _| {
        payload.extend_from_slice(b"trailing")
    });
    assert_eq!(
        RecoveredSessionSnapshot::decode(&trailing, None, &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::Compression
    );
    let depth = rewrite_envelope(checkpoint.as_bytes(), |header, _, _| {
        header.depth = u32::MAX
    });
    assert_eq!(
        RecoveredSessionSnapshot::decode(&depth, None, &options.limits)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::LimitExceeded
    );
    for limits in [
        PersistenceLimits {
            max_envelope_bytes: checkpoint.as_bytes().len() - 1,
            ..options.limits.clone()
        },
        PersistenceLimits {
            max_metadata_bytes: 1,
            ..options.limits.clone()
        },
        PersistenceLimits {
            max_snapshot_bytes: 1,
            ..options.limits.clone()
        },
    ] {
        assert_eq!(
            RecoveredSessionSnapshot::decode(checkpoint.as_bytes(), None, &limits)
                .unwrap_err()
                .kind,
            PersistenceErrorKind::LimitExceeded
        );
    }
    let tiny = PersistenceOptions {
        limits: PersistenceLimits {
            max_envelope_bytes: 1,
            ..options.limits.clone()
        },
        ..options
    };
    assert_eq!(
        SessionCheckpoint::encode(b"snapshot", metadata(), None, &tiny)
            .unwrap_err()
            .kind,
        PersistenceErrorKind::LimitExceeded
    );
}

#[test]
fn recovery_keeps_last_good_checkpoint_and_reports_broken_chains_and_budgets() {
    let metadata = metadata();
    let options = PersistenceOptions::default();
    let first =
        SessionCheckpoint::encode(b"snapshot one", metadata.clone(), None, &options).unwrap();
    let base = RecoveredSessionSnapshot::decode(first.as_bytes(), None, &options.limits).unwrap();
    let second =
        SessionCheckpoint::encode(b"snapshot two", metadata.clone(), Some(&base), &options)
            .unwrap();
    let second_base =
        RecoveredSessionSnapshot::decode(second.as_bytes(), Some(&base), &options.limits).unwrap();
    let third =
        SessionCheckpoint::encode(b"snapshot end", metadata, Some(&second_base), &options).unwrap();
    let mut corrupt = second.as_bytes().to_vec();
    *corrupt.last_mut().unwrap() ^= 1;
    let report = recover_session_checkpoints(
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
        [
            PersistenceErrorKind::Integrity,
            PersistenceErrorKind::MissingBase
        ]
    );
    let report = recover_session_checkpoints(
        [first.as_bytes(), second.as_bytes(), third.as_bytes()],
        &options.limits,
    );
    assert!(report.diagnostics.is_empty());
    assert_eq!(report.snapshot.unwrap().native_snapshot(), b"snapshot end");
    let limits = PersistenceLimits {
        max_recovery_candidates: 1,
        ..options.limits.clone()
    };
    let report = recover_session_checkpoints([first.as_bytes(), second.as_bytes()], &limits);
    assert_eq!(report.candidates_examined, 1);
    assert_eq!(
        report.diagnostics[0].error.kind,
        PersistenceErrorKind::LimitExceeded
    );
    let limits = PersistenceLimits {
        max_recovery_bytes: 12,
        ..options.limits
    };
    let report = recover_session_checkpoints([first.as_bytes(), second.as_bytes()], &limits);
    assert_eq!(report.snapshot.unwrap().native_snapshot(), b"snapshot one");
    assert_eq!(
        report.diagnostics[0].error.kind,
        PersistenceErrorKind::LimitExceeded
    );
}

#[test]
fn retention_preserves_dependency_closure_and_honors_hard_budgets() {
    let mut metadata = metadata();
    metadata.captured_at_unix_ms = 1;
    let options = PersistenceOptions::default();
    let first =
        SessionCheckpoint::encode(b"snapshot one", metadata.clone(), None, &options).unwrap();
    let base = RecoveredSessionSnapshot::decode(first.as_bytes(), None, &options.limits).unwrap();
    metadata.captured_at_unix_ms = 100;
    let second =
        SessionCheckpoint::encode(b"snapshot two", metadata, Some(&base), &options).unwrap();
    let catalog = [first.descriptor().clone(), second.descriptor().clone()];
    let policy = PersistenceRetention {
        max_checkpoints: 2,
        max_encoded_bytes: u64::MAX,
        max_age_ms: Some(10),
    };
    let plan = policy.plan(&catalog, 100).unwrap();
    assert_eq!(plan.keep, [catalog[0].digest, catalog[1].digest]);
    assert!(plan.remove.is_empty());
    let policy = PersistenceRetention {
        max_checkpoints: 1,
        max_age_ms: None,
        ..policy
    };
    let plan = policy.plan(&catalog, 100).unwrap();
    assert_eq!(plan.keep, [catalog[0].digest]);
    assert_eq!(plan.remove, [catalog[1].digest]);
    let policy = PersistenceRetention {
        max_encoded_bytes: 0,
        ..policy
    };
    assert!(policy.plan(&catalog, 100).unwrap().keep.is_empty());
    assert_eq!(
        PersistenceRetention::default()
            .plan(&catalog[1..], 100)
            .unwrap()
            .remove,
        [catalog[1].digest]
    );
}
