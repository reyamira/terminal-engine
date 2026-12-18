use super::*;
use crate::SessionOptions;

const FULL: &[u8] = include_bytes!("../../tests/fixtures/persistence/0.8.0/checkpoint-full.bin");
const DELTA: &[u8] = include_bytes!("../../tests/fixtures/persistence/0.8.0/checkpoint-delta.bin");

#[test]
fn released_0_8_checkpoint_chain_restores_and_rebases_to_current_format() {
    let limits = Limits::default();
    let parsed = envelope::parse_envelope(FULL, &limits).unwrap();
    if parsed.header.native != SnapshotNativeCompatibility::current().unwrap() {
        assert_eq!(
            RecoveredSnapshot::decode(FULL, None, &limits)
                .unwrap_err()
                .kind,
            ErrorKind::IncompatibleNative
        );
        return;
    }
    let base = RecoveredSnapshot::decode(FULL, None, &limits).unwrap();
    assert_eq!(base.metadata().captured_at_unix_ms, 8000);
    let mut restored = base.restore(SessionOptions::default()).unwrap();
    assert_eq!(restored.read("screen", "plain").unwrap(), "released 0.8");
    restored.feed(b"1mRED").unwrap();
    assert_eq!(
        restored.read("screen", "plain").unwrap(),
        "released 0.8 RED"
    );

    assert_eq!(
        RecoveredSnapshot::decode(DELTA, None, &limits)
            .unwrap_err()
            .kind,
        ErrorKind::MissingBase
    );
    let delta = RecoveredSnapshot::decode(DELTA, Some(&base), &limits).unwrap();
    assert_eq!(delta.descriptor().depth, 1);
    assert_eq!(delta.metadata().captured_at_unix_ms, 8001);
    // Rebase the released delta into a standalone current-format checkpoint.
    // This changes the envelope, never the native build or historical identity.
    let migrated = Checkpoint::encode_with_continuation(
        delta.native_snapshot(),
        delta.continuation().cloned(),
        delta.metadata().clone(),
        None,
        &Options::default(),
    )
    .unwrap();
    assert_eq!(migrated.descriptor().base, None);
    let migrated = RecoveredSnapshot::decode(migrated.as_bytes(), None, &limits).unwrap();
    assert_eq!(migrated.native_snapshot(), delta.native_snapshot());
    assert_eq!(migrated.metadata(), delta.metadata());
    let mut restored = migrated.restore(SessionOptions::default()).unwrap();
    assert!(restored.intelligence().agent.is_none());
    restored.feed(b"\\").unwrap();
    assert_eq!(restored.intelligence().agent.unwrap().code_agent, "codex");
    assert_eq!(
        restored.read("screen", "plain").unwrap(),
        "released 0.8 RED"
    );
}

#[test]
fn released_0_8_checkpoint_damage_and_future_versions_do_not_replace_good_data() {
    let limits = Limits::default();
    let mut corrupt = DELTA.to_vec();
    corrupt[PREFIX_LEN] ^= 1;
    assert_eq!(
        RecoveredSnapshot::decode(&corrupt, None, &limits)
            .unwrap_err()
            .kind,
        ErrorKind::Integrity
    );
    let mut future = DELTA.to_vec();
    future[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
    assert_eq!(
        RecoveredSnapshot::decode(&future, None, &limits)
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedVersion
    );
    for end in [0, PREFIX_LEN, DELTA.len() - 1] {
        assert_eq!(
            RecoveredSnapshot::decode(&DELTA[..end], None, &limits)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidEnvelope
        );
    }
    let parsed = envelope::parse_envelope(FULL, &limits).unwrap();
    if parsed.header.native != SnapshotNativeCompatibility::current().unwrap() {
        return;
    }
    let report = recover([FULL, corrupt.as_slice(), future.as_slice()], &limits);
    assert_eq!(
        report.snapshot.unwrap().descriptor().captured_at_unix_ms,
        8000
    );
    assert_eq!(
        report
            .diagnostics
            .iter()
            .map(|entry| entry.error.kind)
            .collect::<Vec<_>>(),
        [ErrorKind::Integrity, ErrorKind::UnsupportedVersion]
    );
}
