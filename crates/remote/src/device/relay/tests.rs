use super::*;
use iroh_relay::http::ProtocolVersion;

fn endpoint(byte: u8) -> EndpointId {
    crate::SecretKey::from_bytes(&[byte; 32]).public()
}

fn request(peer: EndpointId, uri: &str, token: Option<String>) -> ClientRequest {
    let mut request = http::Request::builder().uri(uri);
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let (parts, _) = request.body(()).unwrap().into_parts();
    ClientRequest::new(peer, ProtocolVersion::OLDEST, parts)
}

#[tokio::test]
async fn admission_uses_only_the_handshake_authenticated_key() {
    let approved = endpoint(1);
    let stranger = endpoint(2);
    let policy = Approved::new([approved].into()).unwrap();
    assert_eq!(
        AccessControl::on_connect(&policy, &request(approved, "/relay", None)).await,
        Access::Allow
    );
    let forged_uri = format!("/relay?endpoint={approved}&token={approved}");
    let forged = request(stranger, &forged_uri, Some(approved.to_string()));
    assert!(matches!(
        AccessControl::on_connect(&policy, &forged).await,
        Access::Deny { .. }
    ));
    let empty = Approved::new(BTreeSet::new()).unwrap();
    assert!(matches!(
        AccessControl::on_connect(&empty, &request(approved, "/relay", None)).await,
        Access::Deny { .. }
    ));
}

#[tokio::test]
async fn relay_start_requires_explicit_opt_in_before_file_or_network_io() {
    let config: Config = serde_json::from_value(serde_json::json!({
        "http_bind": "127.0.0.1:0",
        "https_bind": "127.0.0.1:0",
        "certificate": "/does-not-exist/offline.crt",
        "private_key": "/does-not-exist/offline.key",
        "approved": []
    }))
    .unwrap();
    assert!(matches!(
        config.spawn(Path::new(".")).await,
        Err(Error::Denied)
    ));
}

#[test]
fn configuration_cannot_disable_tls_or_add_an_allow_all_fallback() {
    let config = serde_json::json!({
        "enabled": true,
        "http_bind": "127.0.0.1:0",
        "https_bind": "127.0.0.1:0",
        "certificate": "offline.crt",
        "private_key": "offline.key",
        "approved": []
    });
    let mut insecure = config.clone();
    insecure["tls"] = serde_json::Value::Null;
    assert!(serde_json::from_value::<Config>(insecure).is_err());
    let mut insecure = config;
    insecure["allow_all"] = serde_json::json!(true);
    assert!(serde_json::from_value::<Config>(insecure).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn private_keys_require_private_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("offline.key");
    std::fs::write(&path, b"private-test-key").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        read_bounded(&path, true).await,
        Err(Error::Invalid(_))
    ));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        read_bounded(&path, true).await.unwrap(),
        b"private-test-key"
    );
}

// Public test-only credentials. These are never used by a running relay.
const CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----
MIIBYDCCAQagAwIBAgIUaFIMLVWBf/G2lr0Tx2XDUkNTgH0wCgYIKoZIzj0EAwIw
FTETMBEGA1UEAwwKcmVsYXkudGVzdDAgFw0yNjEyMTcxODIwNDJaGA8yMTI2MTEy
MzE4MjA0MlowFTETMBEGA1UEAwwKcmVsYXkudGVzdDBZMBMGByqGSM49AgEGCCqG
SM49AwEHA0IABAmC18IlEp+eHFYSh4qTsbJkxpix4eMC765ngrOFaWqp9p8haUZT
L63PATbKLbOqPPX2JaYnLgsu88DfXUnyiyKjMjAwMB0GA1UdDgQWBBSkmde/EIYy
lHrhvXxPZSIlNqPNejAPBgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMCA0gAMEUC
IA46VHTmOFMCjQwVNrkORKowa2y6b/tFy3n2b/S6Ggv3AiEAuh4bx7N8IAiNvUux
o8deHVfmVzaxlcSerRpyfJyWIKY=
-----END CERTIFICATE-----
";
const PRIVATE_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgDfoGr9O64hO+U2Yk
AZ8KSlWu2XWgU2UXudvsZCuD2wmhRANCAAQJgtfCJRKfnhxWEoeKk7GyZMaYseHj
Au+uZ4KzhWlqqfafIWlGUy+tzwE2yi2zqjz19iWmJy4LLvPA311J8osi
-----END PRIVATE KEY-----
";
const OTHER_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgHWHZrO+DEBb8SM3z
pCzJAwmcMdgJrsG+PhBh+REWuq+hRANCAAR5TvF4towMAX/jts9DJN58y5ft4e1b
1IpYhLUsp9giFOgD+BsGpBPv8qCuBg8pD8vq6kAKslRyVhP03lpW8Hnw
-----END PRIVATE KEY-----
";

fn preflight_fixture() -> (tempfile::TempDir, PathBuf, serde_json::Value) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("relay.crt"), CERTIFICATE).unwrap();
    let key = dir.path().join("relay.key");
    std::fs::write(&key, PRIVATE_KEY).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let config = serde_json::json!({
        "enabled": true,
        "http_bind": "192.0.2.1:80",
        "https_bind": "192.0.2.1:443",
        "certificate": "relay.crt",
        "private_key": "relay.key",
        "approved": [endpoint(1)]
    });
    let path = dir.path().join("relay.json");
    (dir, path, config)
}

#[tokio::test]
async fn preflight_checks_relative_tls_files_without_binding_or_disclosing_keys() {
    let (_dir, path, mut config) = preflight_fixture();
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let report = preflight(&path).await.unwrap();
    assert!(report.enabled);
    assert_eq!(report.approved_endpoints, 1);
    assert!(report.warnings.is_empty());
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains(&endpoint(1).to_string()));
    assert!(!json.contains("PRIVATE KEY"));

    config["enabled"] = false.into();
    config["approved"] = serde_json::json!([]);
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let report = preflight(&path).await.unwrap();
    assert!(!report.enabled);
    assert_eq!(report.approved_endpoints, 0);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("disabled"))
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("no endpoint"))
    );
}

#[tokio::test]
async fn preflight_rejects_invalid_schema_without_echoing_values() {
    let (_dir, path, mut config) = preflight_fixture();
    config["enabled"] = "sensitive-input-value".into();
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let error = preflight(&path).await.unwrap_err().to_string();
    assert!(error.contains("JSON schema at line"));
    assert!(!error.contains("sensitive-input-value"));

    config["enabled"] = true.into();
    config["https_bind"] = config["http_bind"].clone();
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    assert!(
        preflight(&path)
            .await
            .unwrap_err()
            .to_string()
            .contains("different socket addresses")
    );
}

#[tokio::test]
async fn preflight_rejects_missing_malformed_and_mismatched_tls_files() {
    let (dir, path, config) = preflight_fixture();
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    std::fs::write(dir.path().join("relay.crt"), "not a certificate").unwrap();
    assert!(
        preflight(&path)
            .await
            .unwrap_err()
            .to_string()
            .contains("certificate is missing")
    );
    std::fs::write(dir.path().join("relay.crt"), CERTIFICATE).unwrap();
    std::fs::write(dir.path().join("relay.key"), OTHER_KEY).unwrap();
    assert!(
        preflight(&path)
            .await
            .unwrap_err()
            .to_string()
            .contains("certificate and private key")
    );
    std::fs::write(dir.path().join("relay.key"), "not a key").unwrap();
    assert!(
        preflight(&path)
            .await
            .unwrap_err()
            .to_string()
            .contains("private key is missing")
    );
    std::fs::remove_file(dir.path().join("relay.key")).unwrap();
    assert!(
        preflight(&path)
            .await
            .unwrap_err()
            .to_string()
            .contains("private key file")
    );
}
