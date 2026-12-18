use super::*;
use crate::SessionOptions;

const FULL: &[u8] = include_bytes!("../../tests/fixtures/persistence/0.8.0/checkpoint-full.bin");
const DELTA: &[u8] = include_bytes!("../../tests/fixtures/persistence/0.8.0/checkpoint-delta.bin");

// Exercise another published producer without retaining duplicate format fixtures.
fn fixture(name: &str, bundled: &'static [u8]) -> std::borrow::Cow<'static, [u8]> {
    match std::env::var_os("TERMINAL_ENGINE_RELEASE_FIXTURES") {
        Some(directory) => std::fs::read(std::path::Path::new(&directory).join(name))
            .expect("published fixture")
            .into(),
        None => bundled.into(),
    }
}

#[test]
fn released_0_8_checkpoint_chain_restores_and_rebases_to_current_format() {
    let full = fixture("checkpoint-full.bin", FULL);
    let full = full.as_ref();
    let delta = fixture("checkpoint-delta.bin", DELTA);
    let delta = delta.as_ref();
    let limits = Limits::default();
    let parsed = envelope::parse_envelope(full, &limits).unwrap();
    if parsed.header.native != SnapshotNativeCompatibility::current().unwrap() {
        assert_eq!(
            RecoveredSnapshot::decode(full, None, &limits)
                .unwrap_err()
                .kind,
            ErrorKind::IncompatibleNative
        );
        return;
    }
    let base = RecoveredSnapshot::decode(full, None, &limits).unwrap();
    assert_eq!(base.metadata().captured_at_unix_ms, 8000);
    let mut restored = base.restore(SessionOptions::default()).unwrap();
    assert_eq!(restored.read("screen", "plain").unwrap(), "released 0.8");
    restored.feed(b"1mRED").unwrap();
    assert_eq!(
        restored.read("screen", "plain").unwrap(),
        "released 0.8 RED"
    );

    assert_eq!(
        RecoveredSnapshot::decode(delta, None, &limits)
            .unwrap_err()
            .kind,
        ErrorKind::MissingBase
    );
    let delta = RecoveredSnapshot::decode(delta, Some(&base), &limits).unwrap();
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
    let full = fixture("checkpoint-full.bin", FULL);
    let full = full.as_ref();
    let delta = fixture("checkpoint-delta.bin", DELTA);
    let delta = delta.as_ref();
    let limits = Limits::default();
    let mut corrupt = delta.to_vec();
    corrupt[PREFIX_LEN] ^= 1;
    assert_eq!(
        RecoveredSnapshot::decode(&corrupt, None, &limits)
            .unwrap_err()
            .kind,
        ErrorKind::Integrity
    );
    let mut future = delta.to_vec();
    future[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
    assert_eq!(
        RecoveredSnapshot::decode(&future, None, &limits)
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedVersion
    );
    for end in [0, PREFIX_LEN, delta.len() - 1] {
        assert_eq!(
            RecoveredSnapshot::decode(&delta[..end], None, &limits)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidEnvelope
        );
    }
    let parsed = envelope::parse_envelope(full, &limits).unwrap();
    if parsed.header.native != SnapshotNativeCompatibility::current().unwrap() {
        return;
    }
    let report = recover([full, corrupt.as_slice(), future.as_slice()], &limits);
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

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires TERMINAL_ENGINE_ENOSPC_DIR on a private 64 KiB filesystem"]
fn disk_exhaustion_preserves_the_durable_checkpoint_until_replacement_is_stored() {
    use std::io::Write;

    let full = fixture("checkpoint-full.bin", FULL);
    let delta = fixture("checkpoint-delta.bin", DELTA);
    let root = std::env::var_os("TERMINAL_ENGINE_ENOSPC_DIR").expect("private bounded filesystem");
    let directory = tempfile::tempdir_in(root).unwrap();
    let stable = directory.path().join("checkpoint");
    let mut stored = std::fs::File::create(&stable).unwrap();
    stored.write_all(&full).unwrap();
    stored.sync_all().unwrap();
    std::fs::File::open(directory.path())
        .unwrap()
        .sync_all()
        .unwrap();
    let mut filler = std::fs::File::create(directory.path().join("filler")).unwrap();
    let block = [0; 4096];
    let mut exhausted = false;
    for _ in 0..256 {
        if let Err(error) = filler.write_all(&block) {
            assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
            exhausted = true;
            break;
        }
    }
    assert!(
        exhausted,
        "filesystem did not fill within the bounded write attempt"
    );
    let staging = directory.path().join("checkpoint.tmp");
    let mut replacement = std::fs::File::create(&staging).unwrap();
    assert_eq!(
        replacement.write_all(&delta).unwrap_err().kind(),
        std::io::ErrorKind::StorageFull,
    );
    let retained = std::fs::read(&stable).unwrap();
    let incomplete = std::fs::read(&staging).unwrap();
    assert_eq!(retained, full.as_ref());
    let recovered = recover(
        [retained.as_slice(), incomplete.as_slice()],
        &Limits::default(),
    );
    assert_eq!(recovered.diagnostics.len(), 1);
    let mut restored = recovered
        .snapshot
        .unwrap()
        .restore(SessionOptions::default())
        .unwrap();
    restored.feed(b"1mRED").unwrap();
    assert_eq!(
        restored.read("screen", "plain").unwrap(),
        "released 0.8 RED"
    );

    filler.set_len(0).unwrap();
    let metadata = Metadata::capture(&restored, 9000);
    let fresh = Checkpoint::capture(&mut restored, metadata, None, &Options::default()).unwrap();
    replacement.write_all(fresh.as_bytes()).unwrap();
    replacement.sync_all().unwrap();
    std::fs::rename(&staging, &stable).unwrap();
    std::fs::File::open(directory.path())
        .unwrap()
        .sync_all()
        .unwrap();
    let stored = std::fs::read(stable).unwrap();
    let restored = RecoveredSnapshot::decode(&stored, None, &Limits::default())
        .unwrap()
        .restore(SessionOptions::default())
        .unwrap();
    assert_eq!(
        restored.read("screen", "plain").unwrap(),
        "released 0.8 RED"
    );
}
