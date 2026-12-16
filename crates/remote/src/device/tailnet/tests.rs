#![cfg(unix)]

use super::*;
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
};

fn endpoint(byte: u8) -> EndpointId {
    crate::SecretKey::from_bytes(&[byte; 32]).public()
}

fn config() -> Tailnet {
    Tailnet {
        enabled: true,
        socket: PathBuf::from("/unused/offline-test.sock"),
        ..Tailnet::default()
    }
}

fn whois(config: &Tailnet, endpoint: EndpointId, expires: u64) -> Value {
    json!({
        "Node": {"ID": 7, "StableID": "offline-node", "Addresses": ["100.90.0.7/32"], "MachineAuthorized": true},
        "UserProfile": {"ID": 1, "LoginName": "offline@example.invalid"},
        "CapMap": {&config.capability: [{"endpoint": endpoint, "grant": {
            "access": {"write": false, "history": false, "files": false},
            "expires": expires
        }}]}
    })
}

/// This listener exists only below a fresh temporary directory. No test can
/// contact a system daemon, DNS server, or live tailnet.
async fn daemon(
    config: &mut Tailnet,
    status: u16,
    body: Vec<u8>,
    chunked: bool,
    expected: &'static str,
) -> (tempfile::TempDir, tokio::task::JoinHandle<()>) {
    let dir = tempfile::tempdir().unwrap();
    config.socket = dir.path().join("localapi.sock");
    let listener = UnixListener::bind(&config.socket).unwrap();
    let task = tokio::spawn(async move {
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).await.unwrap();
            request.push(byte[0]);
            assert!(request.len() < 4096);
        }
        let request = String::from_utf8(request).unwrap();
        assert!(
            request.starts_with(&format!("GET {expected} HTTP/1.1\r\n")),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("\r\nhost: local-tailscaled.sock\r\n")
        );
        let header = if chunked {
            format!(
                "HTTP/1.1 {status} Test\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
                body.len()
            )
        } else {
            format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
        };
        // A rejected or oversized response may close before all bytes are read.
        if stream.write_all(header.as_bytes()).await.is_ok()
            && stream.write_all(&body).await.is_ok()
            && chunked
        {
            let _ = stream.write_all(b"\r\n0\r\n\r\n").await;
        }
    });
    (dir, task)
}

#[tokio::test]
async fn reads_only_explicit_socket_and_authenticates_bound_node() {
    let mut config = config();
    let peer = endpoint(1);
    let body = serde_json::to_vec(&whois(&config, peer, now() + 3600)).unwrap();
    let (_dir, server) = daemon(
        &mut config,
        200,
        body,
        true,
        "/localapi/v0/whois?addr=100.90.0.7:4242&proto=udp",
    )
    .await;
    let grant = config
        .authorize_peer("100.90.0.7:4242".parse().unwrap(), peer)
        .await
        .unwrap();
    assert_eq!(grant.access, Access::READ_ONLY);
    assert!(grant.expires.unwrap() <= now() + config.max_ttl_secs);
    assert!(grant.expires.unwrap() > now());
    server.await.unwrap();
}

#[tokio::test]
async fn discovers_peers_with_localapi_status() {
    let mut config = config();
    let body = json!({"BackendState":"Running", "Peer":{"nodekey:offline":{"TailscaleIPs":["100.90.0.7"]}}});
    let (_dir, server) = daemon(
        &mut config,
        200,
        serde_json::to_vec(&body).unwrap(),
        false,
        "/localapi/v0/status?peers=true",
    )
    .await;
    assert_eq!(config.peers().await.unwrap(), body);
    server.await.unwrap();
}

#[tokio::test]
async fn disabled_configuration_never_opens_a_socket() {
    let mut config = config();
    config.enabled = false;
    assert!(matches!(config.peers().await, Err(Error::Denied)));
    assert!(matches!(
        config
            .authorize_peer("100.90.0.7:4242".parse().unwrap(), endpoint(1))
            .await,
        Err(Error::Denied)
    ));
}

#[tokio::test]
async fn daemon_errors_and_oversized_bodies_fail_closed() {
    for (status, body) in [
        (403, b"not authorized".to_vec()),
        (200, vec![b' '; MAX_RESPONSE + 1]),
    ] {
        let mut config = config();
        let (_dir, server) = daemon(
            &mut config,
            status,
            body,
            false,
            "/localapi/v0/status?peers=true",
        )
        .await;
        assert!(config.peers().await.is_err());
        server.await.unwrap();
    }
}

#[test]
fn node_evidence_and_application_binding_are_both_required() {
    let config = config();
    let peer = endpoint(1);
    let valid = whois(&config, peer, 2000);
    let ip = "100.90.0.7".parse().unwrap();
    assert!(config.import(valid.clone(), ip, peer, 1000).is_ok());
    let mut cases = Vec::new();
    let mut value = valid.clone();
    value["Node"]["MachineAuthorized"] = json!(false);
    cases.push(value);
    let mut value = valid.clone();
    value["Node"]["Expired"] = json!(true);
    cases.push(value);
    let mut value = valid.clone();
    value["Node"]["KeyExpiry"] = json!("1970-01-01T00:16:40Z");
    cases.push(value);
    let mut value = valid.clone();
    value["Node"]["KeyExpiry"] = json!("not-a-time");
    cases.push(value);
    let mut value = valid.clone();
    value["Node"]["Addresses"] = json!(["100.90.0.8/32"]);
    cases.push(value);
    let mut value = valid.clone();
    value["Node"]["Addresses"] = json!(["100.64.0.0/10"]);
    cases.push(value);
    let mut value = valid.clone();
    value["CapMap"] = json!({"tag:trusted": []});
    cases.push(value);
    let mut value = valid.clone();
    value["CapMap"][&config.capability][0]["endpoint"] = json!(endpoint(2));
    cases.push(value);
    let mut value = valid.clone();
    value["CapMap"][&config.capability][0]["extra"] = json!(true);
    cases.push(value);
    let mut value = valid.clone();
    value["CapMap"][&config.capability][0]["grant"]["expires"] = Value::Null;
    cases.push(value);
    let mut value = valid.clone();
    value["CapMap"][&config.capability][0]["grant"]["expires"] = json!(1000);
    cases.push(value);
    let mut value = valid.clone();
    let binding = value["CapMap"][&config.capability][0].clone();
    value["CapMap"][&config.capability] = json!([binding, binding]);
    cases.push(value);
    for value in cases {
        assert!(matches!(
            config.import(value, ip, peer, 1000),
            Err(Error::Denied)
        ));
    }
    assert!(
        config
            .import(valid, "192.0.2.1".parse().unwrap(), peer, 1000)
            .is_err()
    );
}

#[test]
fn grants_end_before_node_keys_expire() {
    let config = config();
    let peer = endpoint(1);
    let ip = "100.90.0.7".parse().unwrap();
    let mut value = whois(&config, peer, 2000);
    value["Node"]["KeyExpiry"] = json!("1970-01-01T00:17:30Z");
    assert_eq!(
        config
            .import(value.clone(), ip, peer, 1000)
            .unwrap()
            .expires,
        Some(1050)
    );
    value["Node"]["KeyExpiry"] = json!("0001-01-01T00:00:00Z");
    assert_eq!(
        config.import(value, ip, peer, 1000).unwrap().expires,
        Some(1060)
    );
}

#[test]
fn imported_grants_cannot_exceed_local_ceilings() {
    let mut config = config();
    let peer = endpoint(1);
    let ip = "100.90.0.7".parse().unwrap();
    let value = whois(&config, peer, 2000);
    let grant = config.import(value.clone(), ip, peer, 1000).unwrap();
    assert_eq!(grant.expires, Some(1060));
    for permission in ["write", "history", "files"] {
        let mut denied = value.clone();
        denied["CapMap"][&config.capability][0]["grant"]["access"][permission] = json!(true);
        assert!(config.import(denied, ip, peer, 1000).is_err());
    }
    let session: SessionId = serde_json::from_value(json!(crate::Uuid::new_v4())).unwrap();
    config.max_session = Some(session);
    assert!(config.import(value.clone(), ip, peer, 1000).is_err());
    let mut scoped = value;
    scoped["CapMap"][&config.capability][0]["grant"]["session"] = json!(session);
    assert!(config.import(scoped.clone(), ip, peer, 1000).is_ok());
    config.max_access = Access::ALL;
    scoped["CapMap"][&config.capability][0]["grant"]["access"]["files"] = json!(true);
    assert!(config.import(scoped, ip, peer, 1000).is_err());
}

#[test]
fn capability_counts_and_configuration_ttl_are_bounded() {
    let mut config = config();
    let peer = endpoint(1);
    let ip = "100.90.0.7".parse().unwrap();
    let mut value = whois(&config, peer, 2000);
    value["CapMap"][&config.capability] = json!(vec![
        value["CapMap"][&config.capability][0].clone();
        MAX_CAPABILITIES + 1
    ]);
    assert!(config.import(value, ip, peer, 1000).is_err());
    config.max_ttl_secs = 301;
    assert!(
        config
            .import(whois(&config, peer, 2000), ip, peer, 1000)
            .is_err()
    );
}

#[test]
fn tailnet_ranges_do_not_include_public_or_subnet_routes() {
    for ip in ["100.64.0.1", "100.127.255.254", "fd7a:115c:a1e0::7"] {
        assert!(is_tailnet(ip.parse().unwrap()));
    }
    for ip in [
        "100.63.255.255",
        "100.128.0.1",
        "127.0.0.1",
        "192.168.0.1",
        "::1",
        "::ffff:100.90.0.7",
        "fd7a:115c:a1e1::7",
    ] {
        assert!(!is_tailnet(ip.parse().unwrap()));
    }
}
