//! Real TLS relay and PTY proof, with no IP transport or public lookup fallback.
use super::*;
use crate::{
    Access, Client, Host, InputStatus, Launch, Replica, Request, Response, RouteKind, Server, Uuid,
};
use std::{process::Command, time::Duration};

async fn relay_endpoint(key: u8, url: &crate::RelayUrl) -> iroh::Endpoint {
    let roots = rustls_pemfile::certs(&mut Cursor::new(format!(
        "{CERTIFICATE}{OTHER_CERTIFICATE}"
    )))
    .collect::<std::io::Result<Vec<_>>>()
    .unwrap();
    let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .secret_key(crate::SecretKey::from_bytes(&[key; 32]))
        .alpns(vec![
            crate::network::NEGOTIATION_ALPN.to_vec(),
            crate::network::ALPN.to_vec(),
        ])
        .clear_ip_transports()
        .relay_mode(iroh::RelayMode::custom([url.clone()]))
        .ca_tls_config(iroh_relay::tls::CaTlsConfig::custom_roots(roots))
        .bind()
        .await
        .unwrap();
    endpoint.online().await;
    assert!(endpoint.bound_sockets().is_empty());
    endpoint
}

async fn relay_only(client: &Client, remote: EndpointId, url: &crate::RelayUrl) {
    let connection = client.connection().await.unwrap();
    assert_eq!(connection.remote_id(), remote);
    let paths = connection.paths();
    assert!(!paths.is_empty());
    assert!(paths.iter().all(|path| {
        path.is_relay() && path.remote_addr() == &iroh::TransportAddr::Relay(url.clone())
    }));
    let health = client.route_health().await.unwrap();
    assert_eq!(health.selected, Some(RouteKind::Relay));
    assert_eq!(health.direct_paths, 0);
}

async fn input(client: &Client, id: Uuid, bytes: &[u8]) -> terminal_engine::InputReceipt {
    let Response::Input(InputStatus::Accepted { receipt, .. }) = client
        .call(Request::Input {
            id,
            bytes: bytes.to_vec(),
        })
        .await
        .unwrap()
    else {
        panic!("expected accepted PTY input")
    };
    receipt
}

async fn output(replica: &mut Replica, client: &Client, expected: &str) -> String {
    loop {
        let screen = replica.session().unwrap().read("screen", "plain").unwrap();
        assert!(!screen.contains("BAD-INPUT"));
        if screen.lines().any(|line| line.trim_end() == expected) {
            return screen;
        }
        replica.watch(client).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authenticated_terminal_reconnects_after_live_relay_reconfiguration_without_replay() {
    let _exclusive = super::LIVE_RELAY.lock().await;
    tokio::time::timeout(Duration::from_secs(12), async {
        let (dir, path, mut config) = preflight_fixture();
        config["http_bind"] = "127.0.0.1:0".into();
        config["https_bind"] = "127.0.0.1:0".into();
        config["approved"] =
            serde_json::json!([endpoint(1), endpoint(2), endpoint(3), endpoint(4)]);
        let save = |config: &serde_json::Value| {
            std::fs::write(&path, serde_json::to_vec(config).unwrap()).unwrap()
        };
        save(&config);
        let mut relay = LiveRelay::start(&path).await.unwrap();
        let address = relay.health().https_bind;
        let url = format!("https://{address}").parse().unwrap();
        let host_endpoint = relay_endpoint(1, &url).await;
        let app_endpoint = relay_endpoint(2, &url).await;
        let stranger_endpoint = relay_endpoint(4, &url).await;

        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "stty raw -echo || exit; count=0; printf 'READY\\r\\n'; \
             while IFS= read -r line; do \
               case \"$line\" in \
                 write) count=$((count + 1)); printf 'COUNT=%s\\r\\n' \"$count\" ;; \
                 report-*) printf '%s=%s\\r\\n' \"$line\" \"$count\" ;; \
                 *) printf 'BAD-INPUT\\r\\n' ;; \
               esac; \
             done",
        ]);
        let host = Arc::new(
            Host::new(vec![Launch {
                command,
                options: Default::default(),
                history: None,
            }])
            .unwrap(),
        );
        let server = Server::on_shared_endpoint(
            host_endpoint.clone(),
            host.clone(),
            [(app_endpoint.id(), Access::ALL)].into(),
            None,
        )
        .unwrap();
        let route = iroh::EndpointAddr::from(host_endpoint.id()).with_relay_url(url.clone());
        // Relay admission cannot authorize terminal access.
        let stranger = stranger_endpoint
            .connect(route.clone(), crate::network::NEGOTIATION_ALPN)
            .await
            .unwrap();
        assert_eq!(stranger.remote_id(), host_endpoint.id());
        assert!(matches!(
            stranger.closed().await,
            iroh::endpoint::ConnectionError::ApplicationClosed(close)
                if close.error_code == crate::network::DENIED_CLOSE.into()
        ));
        let client = Client::connect_on(app_endpoint.clone(), route)
            .await
            .unwrap();
        relay_only(&client, host_endpoint.id(), &url).await;
        let Response::Sessions(sessions) = client.call(Request::List).await.unwrap() else {
            panic!("expected host sessions")
        };
        let session = sessions[0];
        client.call(Request::Attach { session }).await.unwrap();
        client.call(Request::Claim).await.unwrap();
        let mut replica = Replica::new();
        replica.sync(&client).await.unwrap();
        output(&mut replica, &client, "READY").await;
        let first_id = Uuid::new_v4();
        let first_receipt = input(&client, first_id, b"write\n").await;
        output(&mut replica, &client, "COUNT=1").await;
        let cursor = replica.cursor().unwrap();
        let generation = client.generation();
        let connection = client.connection().await.unwrap();
        let certificate = network_health(address).await;

        // A valid TLS rotation preserves both the QUIC connection and its lease.
        std::fs::write(dir.path().join("relay.crt"), OTHER_CERTIFICATE).unwrap();
        std::fs::write(dir.path().join("relay.key"), OTHER_KEY).unwrap();
        let rotated = relay.reload().await.unwrap();
        assert_eq!(rotated.generation, 2);
        assert!(!rotated.reconnect_required);
        assert_ne!(network_health(address).await, certificate);
        input(&client, Uuid::new_v4(), b"report-rotated\n").await;
        output(&mut replica, &client, "report-rotated=1").await;
        assert_eq!(client.generation(), generation);
        assert_eq!(
            client.connection().await.unwrap().stable_id(),
            connection.stable_id()
        );
        relay_only(&client, host_endpoint.id(), &url).await;

        // Removing another admitted endpoint drains every old-generation relay stream.
        let mut removed = connect(address, 3).await.unwrap();
        ping(&mut removed).await;
        config["approved"] = serde_json::json!([endpoint(1), endpoint(2), endpoint(4)]);
        save(&config);
        let drained = relay.reload().await.unwrap();
        assert_eq!(drained.generation, 3);
        assert!(drained.reconnect_required);
        assert_eq!(relay.health().https_bind, address);
        use futures_util::StreamExt;
        assert!(matches!(removed.next().await, None | Some(Err(_))));
        assert!(connect(address, 3).await.is_err());

        // Replacement authenticates the same peer and restores only the attachment.
        client.reconnect().await.unwrap();
        assert!(client.generation() > generation);
        assert_ne!(
            client.connection().await.unwrap().stable_id(),
            connection.stable_id()
        );
        relay_only(&client, host_endpoint.id(), &url).await;
        let denied_id = Uuid::new_v4();
        assert!(
            client
                .call(Request::Input {
                    id: denied_id,
                    bytes: b"write\n".to_vec()
                })
                .await
                .is_err()
        );
        let Response::Input(InputStatus::Accepted { receipt, delivery }) = client
            .call(Request::Receipt { id: first_id })
            .await
            .unwrap()
        else {
            panic!("expected retained input receipt")
        };
        assert_eq!(receipt, first_receipt);
        assert_eq!(
            delivery.state,
            terminal_engine::InputDeliveryState::Delivered
        );
        assert!(matches!(
            client
                .call(Request::Receipt { id: denied_id })
                .await
                .unwrap(),
            Response::Input(InputStatus::Unknown)
        ));
        replica.sync(&client).await.unwrap();
        assert_eq!(replica.cursor().unwrap().session, cursor.session);
        assert!(replica.cursor().unwrap().sequence >= cursor.sequence);
        assert!(!replica.is_complete());
        client.call(Request::Claim).await.unwrap();
        input(&client, Uuid::new_v4(), b"report-reconnected\n").await;
        // A fresh report is an ordered PTY barrier: reconnect and receipt did not write.
        let screen = output(&mut replica, &client, "report-reconnected=1").await;
        assert!(!screen.contains("COUNT=2"));
        input(&client, Uuid::new_v4(), b"write\n").await;
        input(&client, Uuid::new_v4(), b"report-final\n").await;
        let screen = output(&mut replica, &client, "report-final=2").await;
        assert_eq!(screen.matches("COUNT=1").count(), 1);
        assert_eq!(screen.matches("COUNT=2").count(), 1);
        assert!(!screen.contains("COUNT=3"));
        client.call(Request::Release).await.unwrap();
        client.close().await;
        server.shutdown().await;
        drop(host);
        tokio::join!(
            host_endpoint.close(),
            app_endpoint.close(),
            stranger_endpoint.close()
        );
        relay.shutdown().await.unwrap();
    })
    .await
    .expect("authenticated relay reconfiguration deadline");
}
