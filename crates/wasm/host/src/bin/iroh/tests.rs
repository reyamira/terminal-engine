use super::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use terminal_engine_browser_host::{Gateway, session::Session};
use terminal_engine_remote::{Network, SecretKey};
use tokio::io::AsyncReadExt;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{self, client::IntoClientRequest},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Fixture {
    _directory: tempfile::TempDir,
    gateway: Gateway,
    address: SocketAddr,
    host: Endpoint,
    client: Endpoint,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let token_file = directory.path().join("token");
        std::fs::write(&token_file, TOKEN).unwrap();
        // Distinct loopback addresses model two hosts with the same explicit port.
        let listener = TcpListener::bind("127.0.0.2:0").await.unwrap();
        let destination = listener.local_addr().unwrap();
        let address = SocketAddr::from(([127, 0, 0, 1], destination.port()));
        let companion_listener = TcpListener::bind(address).await.unwrap();
        let session = Session::spawn(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "stty -echo; printf IROH_READY; exec sleep 30".into(),
            ],
            80,
            24,
        )
        .unwrap();
        let gateway = Gateway::new(session, token_file, destination).unwrap();
        let router = gateway.router();
        let gateway_task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let host = Network::direct(SecretKey::generate())
            .bind_protocol(ALPN)
            .await
            .unwrap();
        let policy = serde_json::from_str(r#"{"failover":{"mode":"fast"}}"#).unwrap();
        let client = Network::direct(SecretKey::generate())
            .bind_protocol_with_policy(ALPN, policy)
            .await
            .unwrap();
        // No relay, discovery service, public DNS, or mock transport participates.
        assert!(host.addr().relay_urls().next().is_none());
        assert!(client.addr().relay_urls().next().is_none());
        let server_endpoint = host.clone();
        let client_id = client.id();
        let server_task = tokio::spawn(async move {
            serve(&server_endpoint, client_id, destination)
                .await
                .unwrap();
        });
        let client_endpoint = client.clone();
        let host_addr = host.addr();
        let client_task = tokio::spawn(async move {
            companion(&client_endpoint, host_addr, companion_listener)
                .await
                .unwrap();
        });
        Self {
            _directory: directory,
            gateway,
            address,
            host,
            client,
            tasks: vec![gateway_task, server_task, client_task],
        }
    }

    async fn socket(
        &self,
        origin: Option<&str>,
        host: Option<&str>,
    ) -> std::result::Result<Socket, tungstenite::Error> {
        let mut request = format!("ws://{}/attach", self.address)
            .into_client_request()
            .unwrap();
        if let Some(origin) = origin {
            request
                .headers_mut()
                .insert("origin", origin.parse().unwrap());
        }
        if let Some(host) = host {
            request.headers_mut().insert("host", host.parse().unwrap());
        }
        tokio_tungstenite::connect_async(request)
            .await
            .map(|(socket, _)| socket)
    }

    async fn stop(mut self) {
        self.gateway.shutdown();
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
        self.client.close().await;
        self.host.close().await;
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.gateway.shutdown();
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn send(socket: &mut Socket, value: Value) {
    socket
        .send(tungstenite::Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn next(socket: &mut Socket) -> Value {
    loop {
        let message = socket.next().await.unwrap().unwrap();
        if let tungstenite::Message::Text(text) = message {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_iroh_attaches_real_gateway_and_preserves_rejections() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let fixture = Fixture::new().await;
        let origin = format!("http://{}", fixture.address);
        for bad_origin in [
            None,
            Some("null"),
            Some("https://attacker.example"),
            Some("http://127.0.0.1:1"),
        ] {
            let error = fixture.socket(bad_origin, None).await.unwrap_err();
            assert!(
                matches!(error, tungstenite::Error::Http(response) if response.status() == 403)
            );
        }
        let error = fixture
            .socket(Some("http://attacker.example"), Some("attacker.example"))
            .await
            .unwrap_err();
        assert!(matches!(error, tungstenite::Error::Http(response) if response.status() == 403));
        let mut denied = fixture.socket(Some(&origin), None).await.unwrap();
        send(&mut denied, json!({"type":"attach", "token":"wrong"})).await;
        assert_eq!(next(&mut denied).await["message"], "authentication failed");
        let _ = denied.close(None).await;

        let mut socket = fixture.socket(Some(&origin), None).await.unwrap();
        send(&mut socket, json!({"type":"attach", "token":TOKEN})).await;
        assert_eq!(next(&mut socket).await["type"], "attached");
        assert_eq!(next(&mut socket).await["type"], "writer");
        let frame = next(&mut socket).await;
        assert_eq!(frame["type"], "frame");
        send(&mut socket, json!({"type":"claim"})).await;
        // Control messages remain usable while the first frame waits for an ACK.
        assert_eq!(
            next(&mut socket).await,
            json!({"type":"writer", "active":true})
        );
        socket.close(None).await.unwrap();

        // The same paired endpoint can reconnect, but its new browser connection
        // must not inherit the old writer grant or frame-delta baseline.
        let mut replacement = fixture.socket(Some(&origin), None).await.unwrap();
        send(
            &mut replacement,
            json!({"type":"attach", "token":TOKEN, "deltas":true}),
        )
        .await;
        assert_eq!(next(&mut replacement).await["type"], "attached");
        assert_eq!(
            next(&mut replacement).await,
            json!({"type":"writer", "active":false})
        );
        let snapshot = next(&mut replacement).await;
        assert_eq!(snapshot["type"], "frame");
        assert_eq!(snapshot.get("baseFrame"), Some(&Value::Null));
        assert!(snapshot["viewport"].is_array());
        replacement.close(None).await.unwrap();

        // A valid Iroh identity without the pinned companion grant is rejected.
        let stranger = Network::direct(SecretKey::generate())
            .bind_protocol(ALPN)
            .await
            .unwrap();
        let rejected = async {
            let connection = stranger.connect(fixture.host.addr(), ALPN).await?;
            let (mut tx, mut rx) = connection.open_bi().await?;
            tx.write_all(&fixture.address.port().to_be_bytes()).await?;
            let mut ready = [255];
            rx.read_exact(&mut ready).await?;
            Ok::<_, anyhow::Error>(ready)
        }
        .await;
        assert!(rejected.is_err());
        stranger.close().await;

        // The authenticated peer still cannot choose a different gateway port.
        let connection = fixture
            .client
            .connect(fixture.host.addr(), ALPN)
            .await
            .unwrap();
        let (mut tx, mut rx) = connection.open_bi().await.unwrap();
        let wrong_port = if fixture.address.port() == u16::MAX {
            1
        } else {
            fixture.address.port() + 1
        };
        tx.write_all(&wrong_port.to_be_bytes()).await.unwrap();
        let mut ready = [255];
        assert!(rx.read_exact(&mut ready).await.is_err());
        connection.close(0u32.into(), b"test ended");

        // A companion pinned to another host identity cannot use these routes.
        let mut wrong_identity = fixture.host.addr();
        wrong_identity.id = SecretKey::generate().public();
        let denied =
            tokio::time::timeout(SETUP_DEADLINE, fixture.client.connect(wrong_identity, ALPN))
                .await;
        assert!(!matches!(denied, Ok(Ok(_))));
        fixture.stop().await;
    })
    .await
    .expect("real direct gateway test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_iroh_preserves_tcp_half_close_and_response_bytes() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let listener = TcpListener::bind("127.0.0.2:0").await.unwrap();
        let destination = listener.local_addr().unwrap();
        let local_address = SocketAddr::from(([127, 0, 0, 1], destination.port()));
        let local = TcpListener::bind(local_address).await.unwrap();
        let host = Network::direct(SecretKey::generate())
            .bind_protocol(ALPN)
            .await
            .unwrap();
        let client = Network::direct(SecretKey::generate())
            .bind_protocol(ALPN)
            .await
            .unwrap();
        let server_endpoint = host.clone();
        let peer = client.id();
        let server = tokio::spawn(async move {
            serve(&server_endpoint, peer, destination).await.unwrap();
        });
        let client_endpoint = client.clone();
        let host_addr = host.addr();
        let companion_task = tokio::spawn(async move {
            companion(&client_endpoint, host_addr, local).await.unwrap();
        });
        let response = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            socket.read_to_end(&mut bytes).await.unwrap();
            assert_eq!(bytes, b"unaltered request\r\n");
            socket.write_all(&vec![42; 96 * 1024]).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let mut socket = TcpStream::connect(local_address).await.unwrap();
        socket.write_all(b"unaltered request\r\n").await.unwrap();
        socket.shutdown().await.unwrap();
        let mut bytes = Vec::new();
        socket.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, vec![42; 96 * 1024]);
        response.await.unwrap();
        server.abort();
        companion_task.abort();
        let _ = server.await;
        let _ = companion_task.await;
        client.close().await;
        host.close().await;
    })
    .await
    .expect("TCP half-close test timed out");
}

#[test]
fn tunnel_rejects_public_or_implicit_ports() {
    assert!(validate_loopback("0.0.0.0:8080".parse().unwrap()).is_err());
    assert!(validate_loopback("192.0.2.1:8080".parse().unwrap()).is_err());
    assert!(validate_loopback("127.0.0.1:0".parse().unwrap()).is_err());
    assert!(validate_loopback("[::1]:8080".parse().unwrap()).is_ok());
    assert!(validate_companion("127.0.0.2:8080".parse().unwrap()).is_err());
    assert!(validate_companion("127.0.0.1:8080".parse().unwrap()).is_ok());
}
