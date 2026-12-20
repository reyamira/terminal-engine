use super::*;
use std::os::unix::fs::symlink;
use terminal_engine_remote::SecretKey;

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let state = open(&root.path().join("state")).unwrap();
    (root, state)
}

fn fixture_config(approved: &[u8]) -> Config {
    Config {
        enabled: true,
        http_bind: "127.0.0.1:8080".parse().unwrap(),
        https_bind: "127.0.0.1:8443".parse().unwrap(),
        certificate: "source.crt".into(),
        private_key: "source.key".into(),
        approved: approved
            .iter()
            .map(|byte| SecretKey::from_bytes(&[*byte; 32]).public())
            .collect(),
    }
}

fn fixture_release(state: &Path, approved: &[u8]) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let directory = state.join("releases").join(&id);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let mut config = fixture_config(approved);
    config.certificate = "relay.crt".into();
    config.private_key = "relay.key".into();
    let (cert, key) = super::super::test_identity();
    atomic_file(&directory.join("relay.crt"), cert.as_bytes()).unwrap();
    atomic_file(&directory.join("relay.key"), key.as_bytes()).unwrap();
    write_json(&directory.join("relay.json"), &config).unwrap();
    id
}

#[test]
fn state_and_lock_require_private_owned_regular_storage() {
    let (root, state) = fixture();
    assert!(state.is_absolute());
    assert_eq!(fs::metadata(&state).unwrap().mode() & 0o777, 0o700);
    assert_eq!(
        fs::metadata(state.join("releases")).unwrap().mode() & 0o777,
        0o700
    );
    fs::set_permissions(&state, fs::Permissions::from_mode(0o750)).unwrap();
    assert!(open(&state).is_err());
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let held = lock(&state).unwrap();
    assert!(lock(&state).unwrap_err().to_string().contains("in use"));
    assert_eq!(held.metadata().unwrap().mode() & 0o777, 0o600);
    drop(held);
    drop(lock(&state).unwrap());
    fs::remove_file(state.join("lock")).unwrap();
    let target = root.path().join("not-a-lock");
    fs::write(&target, b"unchanged").unwrap();
    symlink(&target, state.join("lock")).unwrap();
    assert!(lock(&state).is_err());
    assert_eq!(fs::read(target).unwrap(), b"unchanged");
}

#[test]
fn bounded_reads_follow_acme_links_but_reject_public_keys_and_special_files() {
    let (root, _) = fixture();
    let key = root.path().join("key.pem");
    fs::write(&key, b"key snapshot").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(
        read(&key, true)
            .unwrap_err()
            .to_string()
            .contains("group or other")
    );
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let link = root.path().join("privkey.pem");
    symlink(&key, &link).unwrap();
    assert_eq!(read(&link, true).unwrap(), b"key snapshot");
    assert!(read(root.path(), false).is_err());
    let fifo = root.path().join("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR,
        0,
    )
    .unwrap();
    assert!(read(&fifo, false).is_err());
    let large = root.path().join("large");
    File::create(&large)
        .unwrap()
        .set_len(LIMIT as u64 + 1)
        .unwrap();
    assert!(read(&large, false).is_err());
}

#[test]
fn release_ids_and_current_pointer_cannot_escape_retained_releases() {
    let (_root, state) = fixture();
    let id = fixture_release(&state, &[]);
    for invalid in [
        "../outside",
        &"f".repeat(31),
        &"/".repeat(32),
        &"F".repeat(32),
    ] {
        assert!(release(&state, invalid).is_err());
    }
    let alias = "a".repeat(32);
    symlink(&id, state.join("releases").join(&alias)).unwrap();
    assert!(release(&state, &alias).is_err());
    activate(&state, &id).unwrap();
    assert_eq!(current(&state).unwrap(), id);
    fs::remove_file(state.join("current")).unwrap();
    symlink(release(&state, &id).unwrap(), state.join("current")).unwrap();
    assert!(current(&state).is_err());
    fs::remove_file(state.join("current")).unwrap();
    symlink(format!("releases/{id}/"), state.join("current")).unwrap();
    assert!(current(&state).is_err());
}

#[test]
fn transaction_records_preserve_ids_and_rollback_never_restores_admission() {
    let (_root, state) = fixture();
    let old = fixture_release(&state, &[1, 2]);
    let target = fixture_release(&state, &[1]);
    check_rollback(&state, &old, &target).unwrap();
    assert!(
        check_rollback(&state, &target, &old)
            .unwrap_err()
            .to_string()
            .contains("restore admission")
    );
    activate(&state, &old).unwrap();
    pending(&state, &old, &target).unwrap();
    activate(&state, &target).unwrap();
    assert_eq!(current(&state).unwrap(), target);
    let record: serde_json::Value = read_json(&state.join("pending.json")).unwrap();
    assert_eq!(record, serde_json::json!({"old": old, "new": target}));
    assert!(ensure_clean(&state).is_err());
    remember(&state, &old).unwrap();
    assert_eq!(previous(&state).unwrap(), old);
    assert_eq!(
        fs::metadata(state.join("pending.json")).unwrap().mode() & 0o777,
        0o600
    );
    clear_pending(&state).unwrap();
    clear_pending(&state).unwrap();
    ensure_clean(&state).unwrap();
    symlink("missing", state.join("pending.json")).unwrap();
    assert!(ensure_clean(&state).is_err());
}

#[tokio::test]
async fn staging_snapshots_acme_symlinks_with_private_files_and_metadata() {
    let (root, state) = fixture();
    let config_path = root.path().join("relay.json");
    write_json(&config_path, &fixture_config(&[1])).unwrap();
    let (cert, key) = super::super::test_identity();
    atomic_file(&root.path().join("source.crt"), cert.as_bytes()).unwrap();
    atomic_file(&root.path().join("actual.key"), key.as_bytes()).unwrap();
    symlink("actual.key", root.path().join("source.key")).unwrap();
    let ca = root.path().join("trust.crt");
    atomic_file(&ca, cert.as_bytes()).unwrap();
    let id = stage(
        &state,
        &config_path,
        "https://127.0.0.1:8443/healthz",
        Some(&ca),
    )
    .await
    .unwrap();
    assert_eq!(id.len(), 32);
    let directory = release(&state, &id).unwrap();
    atomic_file(&root.path().join("actual.key"), b"renewed key").unwrap();
    assert_eq!(
        read(&directory.join("relay.key"), true).unwrap(),
        key.as_bytes()
    );
    assert_eq!(
        read(&directory.join("ca.crt"), false).unwrap(),
        cert.as_bytes()
    );
    let staged = config(&state, &id).unwrap();
    assert_eq!(staged.certificate, Path::new("relay.crt"));
    assert_eq!(staged.private_key, Path::new("relay.key"));
    assert_eq!(staged.approved, fixture_config(&[1]).approved);
    let deployment: tls::Deployment = read_json(&directory.join("deployment.json")).unwrap();
    assert_eq!(deployment.probe_url, "https://127.0.0.1:8443/healthz");
    assert!(deployment.custom_ca);
    assert_eq!(
        deployment.certificate_sha256,
        tls::fingerprint(cert.as_bytes()).unwrap()
    );
    for name in [
        "relay.crt",
        "relay.key",
        "relay.json",
        "ca.crt",
        "deployment.json",
    ] {
        assert_eq!(
            fs::metadata(directory.join(name)).unwrap().mode() & 0o777,
            0o600
        );
    }
    assert!(!exists(&state.join("current")).unwrap());
    assert!(!exists(&state.join("pending.json")).unwrap());
}

#[tokio::test]
async fn failed_staging_cleans_only_its_new_release() {
    let (root, state) = fixture();
    let retained = fixture_release(&state, &[1]);
    let mut disabled = fixture_config(&[]);
    disabled.enabled = false;
    let config_path = root.path().join("relay.json");
    write_json(&config_path, &disabled).unwrap();
    let (cert, key) = super::super::test_identity();
    atomic_file(&root.path().join("source.crt"), cert.as_bytes()).unwrap();
    atomic_file(&root.path().join("source.key"), key.as_bytes()).unwrap();
    assert!(
        stage(&state, &config_path, "https://127.0.0.1/healthz", None)
            .await
            .is_err()
    );
    let remaining: Vec<_> = fs::read_dir(state.join("releases"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(remaining, vec![std::ffi::OsString::from(retained)]);
}

#[tokio::test]
async fn offline_bootstrap_and_recovery_hold_the_lock_and_preserve_revocations() {
    let (_root, state) = fixture();
    let old = fixture_release(&state, &[1, 2]);
    let target = fixture_release(&state, &[1]);
    let held = lock(&state).unwrap();
    assert!(
        initialize(&state, &old, false)
            .await
            .unwrap_err()
            .to_string()
            .contains("in use")
    );
    assert!(!exists(&state.join("current")).unwrap());
    drop(held);
    initialize(&state, &old, false).await.unwrap();
    assert!(initialize(&state, &target, false).await.is_err());
    assert!(initialize(&state, &target, true).await.is_err());
    pending(&state, &old, &target).unwrap();
    activate(&state, &target).unwrap();
    assert!(
        initialize(&state, &old, true)
            .await
            .unwrap_err()
            .to_string()
            .contains("restore admission")
    );
    assert_eq!(current(&state).unwrap(), target);
    assert!(ensure_clean(&state).is_err());
    initialize(&state, &target, true).await.unwrap();
    assert_eq!(current(&state).unwrap(), target);
    ensure_clean(&state).unwrap();
}
