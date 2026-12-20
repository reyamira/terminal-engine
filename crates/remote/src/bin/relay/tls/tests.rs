use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;

fn metadata(directory: &Path, probe_url: &str, certificate_sha256: String) {
    let record = Deployment {
        probe_url: probe_url.to_owned(),
        custom_ca: true,
        certificate_sha256,
    };
    std::fs::write(
        directory.join("deployment.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}

#[test]
fn probe_urls_reject_plaintext_credentials_other_paths_queries_fragments_and_zero_port() {
    for value in [
        "http://relay.test/healthz",
        "https://secret@relay.test/healthz",
        "https://relay.test/healthz?token=secret",
        "https://relay.test/other",
        "https://relay.test:0/healthz",
        "https://relay.test/healthz#fragment",
        "https://@relay.test/healthz",
        "https://:secret@relay.test/healthz",
        "https://relay.test/healthz?",
        "https://relay.test/healthz#",
        "https://relay.test:65536/healthz",
        "https://relay.test:invalid/healthz",
        "https:///healthz",
        "https:relay.test/healthz",
        "https://relay.test/other/../healthz",
        "https://relay.test\\other/healthz",
        " https://relay.test/healthz",
        "https://relay.test/healthz\n",
    ] {
        assert!(validate_url(value).is_err(), "accepted {value:?}");
    }
    for value in [
        "https://relay.test/healthz",
        "https://relay.test:8443/healthz",
        "https://127.0.0.1/healthz",
        "https://[::1]:8443/healthz",
    ] {
        let target = validate_url(value).unwrap();
        assert_eq!(target.path(), "/healthz");
        assert!(!hostname(&target).contains(['[', ']']));
    }
}

async fn endpoint(response: Vec<u8>) -> (String, tempfile::TempDir, JoinHandle<Vec<u8>>) {
    let (cert, key) = super::super::test_identity();
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("ca.crt"), &cert).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("https://{address}/healthz");
    metadata(
        directory.path(),
        &url,
        fingerprint(cert.as_bytes()).unwrap(),
    );
    let mut config = rustls::ServerConfig::builder_with_provider(default_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            certificates(cert.as_bytes()).unwrap(),
            PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
        )
        .unwrap();
    config.send_tls13_tickets = 0;
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let task = tokio::spawn(async move {
        tokio::time::timeout(DEADLINE, async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(socket).await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while request.len() < 4096 && !request.windows(4).any(|part| part == b"\r\n\r\n") {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => request.extend_from_slice(&buffer[..count]),
                }
            }
            if !request.is_empty() {
                let _ = stream.write_all(&response).await;
                let _ = stream.shutdown().await;
            }
            request
        })
        .await
        .unwrap()
    });
    (url, directory, task)
}

fn response(status: u16, body: &[u8]) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 {status} Result\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body);
    response
}

#[tokio::test]
async fn another_certificate_cannot_receive_a_health_request() {
    let (url, directory, server) = endpoint(response(200, br#"{"status":"ok"}"#)).await;
    metadata(directory.path(), &url, "0".repeat(64));
    let error = probe(directory.path()).await.unwrap_err();
    assert!(error.to_string().contains("different certificate"));
    assert!(server.await.unwrap().is_empty());
}

#[tokio::test]
async fn health_requires_ok_status_and_a_bounded_json_body_without_redirects() {
    let mut boundary = br#"{"status":"ok"}"#.to_vec();
    boundary.resize(BODY_LIMIT, b' ');
    let mut excessive = boundary.clone();
    excessive.push(b' ');
    for (status, body, expected) in [
        (200, boundary, true),
        (200, excessive, false),
        (302, br#"{"status":"ok"}"#.to_vec(), false),
        (200, br#"{"status":"failed"}"#.to_vec(), false),
        (200, b"invalid JSON".to_vec(), false),
    ] {
        let (_, directory, server) = endpoint(response(status, &body)).await;
        assert_eq!(probe(directory.path()).await.is_ok(), expected);
        let request = server.await.unwrap();
        assert!(request.starts_with(b"GET /healthz HTTP/1.1\r\n"));
        assert_eq!(
            request.windows(4).filter(|part| *part == b"GET ").count(),
            1
        );
    }
}

#[tokio::test]
async fn chunked_health_body_cannot_bypass_the_body_limit() {
    let mut wire =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
    wire.extend_from_slice(b"e\r\n{\"status\":\"ok\"}\r\n");
    wire.extend_from_slice(format!("{:x}\r\n", BODY_LIMIT).as_bytes());
    wire.extend(std::iter::repeat_n(b' ', BODY_LIMIT));
    wire.extend_from_slice(b"\r\n0\r\n\r\n");
    let (_, directory, server) = endpoint(wire).await;
    assert!(probe(directory.path()).await.is_err());
    assert!(!server.await.unwrap().is_empty());
}
