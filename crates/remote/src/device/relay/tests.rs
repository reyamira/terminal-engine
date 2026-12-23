use super::*;
use iroh_relay::http::ProtocolVersion;

#[cfg(unix)]
mod reconnect;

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

struct TestIdentity {
    certificate: String,
    key: String,
}

fn test_identities() -> &'static [TestIdentity; 2] {
    static IDENTITIES: std::sync::LazyLock<[TestIdentity; 2]> = std::sync::LazyLock::new(|| {
        std::array::from_fn(|_| {
            let key = rcgen::KeyPair::generate().unwrap();
            let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
            let now = time::OffsetDateTime::now_utc();
            params.not_before = now - time::Duration::minutes(1);
            params.not_after = now + time::Duration::hours(1);
            params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
            params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
            TestIdentity {
                certificate: params.self_signed(&key).unwrap().pem(),
                key: key.serialize_pem(),
            }
        })
    });
    &IDENTITIES
}

fn preflight_fixture() -> (tempfile::TempDir, PathBuf, serde_json::Value) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("relay.crt"),
        &test_identities()[0].certificate,
    )
    .unwrap();
    let key = dir.path().join("relay.key");
    std::fs::write(&key, &test_identities()[0].key).unwrap();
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
    std::fs::write(
        dir.path().join("relay.crt"),
        &test_identities()[0].certificate,
    )
    .unwrap();
    std::fs::write(dir.path().join("relay.key"), &test_identities()[1].key).unwrap();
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

fn test_roots() -> Vec<CertificateDer<'static>> {
    test_identities()
        .iter()
        .flat_map(|identity| CertificateDer::pem_slice_iter(identity.certificate.as_bytes()))
        .collect::<std::result::Result<_, _>>()
        .unwrap()
}

fn test_tls() -> rustls::ClientConfig {
    let roots = test_roots();
    iroh_relay::tls::CaTlsConfig::custom_roots(roots)
        .client_config(iroh_relay::tls::default_provider())
        .unwrap()
}

async fn connect(
    address: SocketAddr,
    key: u8,
) -> std::result::Result<iroh_relay::client::Client, iroh_relay::client::ConnectError> {
    iroh_relay::client::ClientBuilder::new(
        format!("https://{address}")
            .parse::<crate::RelayUrl>()
            .unwrap(),
        crate::SecretKey::from_bytes(&[key; 32]),
        Default::default(),
    )
    .tls_client_config(test_tls())
    .connect()
    .await
}

async fn ping(client: &mut iroh_relay::client::Client) {
    use futures_util::{SinkExt, StreamExt};
    use iroh_relay::protos::relay::{ClientToRelayMsg, RelayToClientMsg};
    client.send(ClientToRelayMsg::Ping([42; 8])).await.unwrap();
    loop {
        match client.next().await.unwrap().unwrap() {
            RelayToClientMsg::Pong(data) => {
                assert_eq!(data, [42; 8]);
                break;
            }
            RelayToClientMsg::Ping(data) => {
                client.send(ClientToRelayMsg::Pong(data)).await.unwrap()
            }
            _ => {}
        }
    }
}

type TestTlsStream = rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>;

fn tls_stream(address: SocketAddr) -> TestTlsStream {
    let socket =
        std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_secs(2)).unwrap();
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    socket
        .set_write_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let connection =
        rustls::ClientConnection::new(Arc::new(test_tls()), address.ip().into()).unwrap();
    rustls::StreamOwned::new(connection, socket)
}

async fn stalled_upgrade(address: SocketAddr) -> TestTlsStream {
    tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let mut stream = tls_stream(address);
        let request = format!(
            "GET /relay HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: {}\r\n\r\n",
            ProtocolVersion::OLDEST.to_str()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut headers = Vec::new();
        while !headers.ends_with(b"\r\n\r\n") {
            assert!(headers.len() < 8192);
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            headers.push(byte[0]);
        }
        assert!(headers.starts_with(b"HTTP/1.1 101"));
        // Do not answer the relay authentication challenge. The upgraded
        // establishment task is detached from the upstream HTTP supervisor.
        stream
    }).await.unwrap()
}

async fn assert_upgrade_closed(mut stream: TestTlsStream) {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut challenge = Vec::new();
        match stream.read_to_end(&mut challenge) {
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
                ) => {}
            Err(error) => panic!("old upgraded handshake remained open: {error}"),
        }
    })
    .await
    .unwrap();
}

async fn network_health(address: SocketAddr) -> Vec<u8> {
    tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let mut stream = tls_stream(address);
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = Vec::new();
        // The upstream HTTP server can close TCP without a TLS close_notify.
        match stream.read_to_end(&mut response) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {}
            Err(error) => panic!("health response: {error}"),
        }
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.contains("\"status\":\"ok\""));
        stream.conn.peer_certificates().unwrap()[0].to_vec()
    })
    .await
    .unwrap()
}

// Don't rebind another live relay during the closed-listener checks.
static LIVE_RELAY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_relay_reload_rotates_tls_revokes_admission_and_preserves_invalid_changes() {
    use futures_util::StreamExt;
    let _exclusive = LIVE_RELAY.lock().await;
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let (dir, path, mut config) = preflight_fixture();
        config["http_bind"] = "127.0.0.1:0".into();
        config["https_bind"] = "127.0.0.1:0".into();
        let save = |value: &serde_json::Value| {
            std::fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap()
        };
        save(&config);
        let mut relay = LiveRelay::start(&path).await.unwrap();
        let initial = relay.health();
        assert!(initial.running);
        let address = initial.https_bind;
        let certificate = network_health(address).await;
        let mut first = connect(address, 1).await.unwrap();
        ping(&mut first).await;
        assert!(connect(address, 2).await.is_err());

        // Invalid files and listener/enable changes cannot disrupt active clients.
        for (field, value) in [
            ("http_bind", serde_json::json!("127.0.0.1:1")),
            ("enabled", serde_json::json!(false)),
            ("private_key", serde_json::json!("missing.key")),
            ("approved", serde_json::json!(["not-an-endpoint"])),
        ] {
            let mut invalid = config.clone();
            invalid[field] = value;
            save(&invalid);
            assert!(relay.reload().await.is_err());
            assert_eq!(relay.health().generation, 1);
            ping(&mut first).await;
            assert_eq!(network_health(address).await, certificate);
        }
        save(&config);
        std::fs::write(
            dir.path().join("relay.crt"),
            &test_identities()[1].certificate,
        )
        .unwrap();
        assert!(relay.reload().await.is_err()); // certificate/key mismatch
        ping(&mut first).await;
        assert_eq!(network_health(address).await, certificate);

        // Rotate both TLS files and add admission without reconnecting existing peers.
        std::fs::write(dir.path().join("relay.key"), &test_identities()[1].key).unwrap();
        config["approved"] = serde_json::json!([endpoint(1), endpoint(2)]);
        save(&config);
        assert!(!relay.reload().await.unwrap().reconnect_required);
        assert_ne!(network_health(address).await, certificate);
        ping(&mut first).await;
        let mut second = connect(address, 2).await.unwrap();
        ping(&mut second).await;

        let upgrade = stalled_upgrade(address).await;
        config["approved"] = serde_json::json!([endpoint(2)]);
        save(&config);
        assert!(relay.reload().await.unwrap().reconnect_required);
        assert_eq!(relay.health().https_bind, address);
        assert!(matches!(first.next().await, None | Some(Err(_))));
        assert!(matches!(second.next().await, None | Some(Err(_))));
        assert_upgrade_closed(upgrade).await;
        assert!(connect(address, 1).await.is_err());
        let mut second = connect(address, 2).await.unwrap();
        ping(&mut second).await;
        network_health(address).await;

        // Removing the final ID must not fall back to open admission. A later
        // addition can restore admission, but never revive an old connection.
        config["approved"] = serde_json::json!([]);
        save(&config);
        assert!(relay.reload().await.unwrap().reconnect_required);
        assert_eq!(relay.health().approved_endpoints, 0);
        assert!(matches!(second.next().await, None | Some(Err(_))));
        assert!(connect(address, 1).await.is_err());
        assert!(connect(address, 2).await.is_err());
        config["approved"] = serde_json::json!([endpoint(2)]);
        save(&config);
        assert!(!relay.reload().await.unwrap().reconnect_required);
        let mut second = connect(address, 2).await.unwrap();
        ping(&mut second).await;
        let upgrade = stalled_upgrade(address).await;
        relay.shutdown().await.unwrap();
        assert!(matches!(second.next().await, None | Some(Err(_))));
        assert_upgrade_closed(upgrade).await;
        assert!(tokio::net::TcpStream::connect(address).await.is_err());
        assert!(
            tokio::net::TcpStream::connect(initial.http_bind)
                .await
                .is_err()
        );
    })
    .await
    .expect("loopback relay management deadline");
}
