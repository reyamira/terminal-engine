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
