#![cfg(unix)]

use std::{fs, process::Command, time::Duration};

use terminal_engine_remote::{
    Access, CHUNK, Client, Files, Host, InputStatus, Launch, Lifecycle, Network, Replica, Request,
    Response, SecretKey, Server, SessionId, Uuid,
};

// A real PTY reports effects, not terminal echo or transport acknowledgements.
fn host(count: usize) -> Host {
    Host::new(
        (0..count)
            .map(|_| {
                let mut command = Command::new("/bin/sh");
                command.args([
                    "-c",
                    "stty raw -echo || exit; count=0; printf 'READY\\r\\n'; \
                     while IFS= read -r line; do \
                       case \"$line\" in \
                         write) count=$((count + 1)); printf 'COUNT=%s\\r\\n' \"$count\" ;; \
                         report) printf 'REPORT=%s\\r\\n' \"$count\" ;; \
                         *) printf 'BAD-INPUT\\r\\n' ;; \
                       esac; \
                     done",
                ]);
                Launch {
                    command,
                    options: Default::default(),
                    history: None,
                }
            })
            .collect(),
    )
    .unwrap()
}

async fn sessions(client: &Client) -> Vec<SessionId> {
    let Response::Sessions(sessions) = client.call(Request::List).await.unwrap() else {
        panic!("expected sessions")
    };
    sessions
}

async fn attach(client: &Client, session: SessionId) {
    assert!(matches!(
        client.call(Request::Attach { session }).await.unwrap(),
        Response::Attached(attached) if attached == session
    ));
}

async fn input(client: &Client, id: Uuid, bytes: &[u8]) -> InputStatus {
    let Response::Input(status @ InputStatus::Accepted { .. }) = client
        .call(Request::Input {
            id,
            bytes: bytes.to_vec(),
        })
        .await
        .unwrap()
    else {
        panic!("expected accepted input")
    };
    status
}

async fn output(replica: &mut Replica, client: &Client, expected: &str) {
    loop {
        let screen = replica.session().unwrap().read("screen", "plain").unwrap();
        assert!(!screen.contains("BAD-INPUT"), "unexpected PTY input");
        if screen.lines().any(|line| line.trim_end() == expected) {
            return;
        }
        replica.watch(client).await.unwrap();
    }
}

#[tokio::test]
async fn input_and_watch_progress_during_bidirectional_multichunk_transfer() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let shared = tempfile::tempdir().unwrap();
        let key = SecretKey::generate();
        let payload: Vec<_> = (0..CHUNK * 4 + 17).map(|i| (i % 251) as u8).collect();
        fs::write(shared.path().join("source"), &payload).unwrap();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            host(1),
            [(key.public(), Access::ALL)].into(),
            Some(Files::new(shared.path().to_owned(), payload.len() as u64).unwrap()),
        )
        .await
        .unwrap();
        let client = Client::connect(Network::direct(key), server.addr())
            .await
            .unwrap();
        let session = sessions(&client).await[0];
        attach(&client, session).await;
        client.call(Request::Claim).await.unwrap();
        let mut replica = Replica::new();
        replica.sync(&client).await.unwrap();
        output(&mut replica, &client, "READY").await;

        let mut received = Vec::with_capacity(payload.len());
        for (index, bytes) in payload.chunks(CHUNK).enumerate() {
            let offset = (index * CHUNK) as u64;
            let finish = offset + bytes.len() as u64 == payload.len() as u64;
            // The upload stays staged across all rounds. Each round runs a watch,
            // input, upload, and download on one authenticated connection.
            let marker = format!("COUNT={}", index + 1);
            let (_, downloaded) = tokio::join!(output(&mut replica, &client, &marker), async {
                let (uploaded, downloaded, _) = tokio::join!(
                    client.call(Request::Upload {
                        name: "uploaded".into(),
                        offset,
                        bytes: bytes.to_vec(),
                        finish,
                    }),
                    client.call(Request::Download {
                        name: "source".into(),
                        offset
                    }),
                    input(&client, Uuid::new_v4(), b"write\n"),
                );
                assert!(
                    matches!(uploaded.unwrap(), Response::Uploaded { offset: end }
                        if end == offset + bytes.len() as u64)
                );
                let Response::Chunk {
                    offset: start,
                    bytes: chunk,
                    eof,
                } = downloaded.unwrap()
                else {
                    panic!("expected download chunk")
                };
                assert_eq!(start, offset);
                assert_eq!(chunk, bytes);
                assert_eq!(eof, finish);
                chunk
            });
            received.extend_from_slice(&downloaded);
        }
        assert_eq!(received, payload);
        assert_eq!(fs::read(shared.path().join("uploaded")).unwrap(), payload);
        input(&client, Uuid::new_v4(), b"report\n").await;
        output(&mut replica, &client, "REPORT=5").await;
        client.close().await;
        server.shutdown().await;
    })
    .await
    .expect("concurrent real-transport deadline");
}

#[tokio::test]
async fn lost_connection_recovery_replaces_only_its_own_writer_lease() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let key = SecretKey::generate();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            host(2),
            [(key.public(), Access::ALL)].into(),
            None,
        )
        .await
        .unwrap();
        // Independent tabs deliberately share one device identity.
        let first = Client::connect(Network::direct(key.clone()), server.addr())
            .await
            .unwrap();
        let other = Client::connect(Network::direct(key), server.addr())
            .await
            .unwrap();
        let ids = sessions(&first).await;
        attach(&first, ids[0]).await;
        attach(&other, ids[1]).await;
        first.call(Request::Claim).await.unwrap();
        other.call(Request::Claim).await.unwrap();
        let mut replica = Replica::new();
        replica.sync(&first).await.unwrap();
        output(&mut replica, &first, "READY").await;
        let accepted = Uuid::new_v4();
        let InputStatus::Accepted { receipt, .. } = input(&first, accepted, b"write\n").await
        else {
            unreachable!()
        };
        output(&mut replica, &first, "COUNT=1").await;
        let active = server
            .active()
            .into_iter()
            .find(|c| c.session == Some(ids[0]))
            .unwrap();
        let mut lifecycle = first.subscribe_lifecycle();
        assert!(server.disconnect(active.id));
        lifecycle
            .wait_for(|state| *state == Lifecycle::Disconnected)
            .await
            .unwrap();
        first.reconnect().await.unwrap();
        replica.sync(&first).await.unwrap();
        assert_eq!(replica.cursor().unwrap().session, ids[0]);
        assert!(
            first
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"write\n".to_vec()
                })
                .await
                .is_err()
        );
        // Recovering tab A must not revoke tab B, even on the same engine key.
        input(&other, Uuid::new_v4(), b"write\n").await;
        let mut other_replica = Replica::new();
        other_replica.sync(&other).await.unwrap();
        output(&mut other_replica, &other, "COUNT=1").await;
        assert!(first.call(Request::Claim).await.is_ok());
        let InputStatus::Accepted {
            receipt: retried, ..
        } = input(&first, accepted, b"write\n").await
        else {
            unreachable!()
        };
        assert_eq!(retried, receipt);
        input(&first, Uuid::new_v4(), b"report\n").await;
        output(&mut replica, &first, "REPORT=1").await;
        assert!(
            other
                .call(Request::Resize {
                    columns: 91,
                    rows: 23
                })
                .await
                .is_ok()
        );
        first.close().await;
        other.close().await;
        server.shutdown().await;
    })
    .await
    .expect("connection loss and isolated lease recovery deadline");
}

#[tokio::test]
async fn scaled_service_churn_does_not_retain_authority_or_partial_transfers() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let shared = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let key = SecretKey::generate();
        // Reuse the share and identity across shutdowns, as a long-lived deployment does.
        for generation in 0..6 {
            let server = Server::bind(
                Network::direct(SecretKey::generate()),
                host(1),
                [(key.public(), Access::ALL)].into(),
                Some(Files::new(shared.path().to_owned(), CHUNK as u64).unwrap()),
            )
            .await
            .unwrap();
            let client = Client::connect(Network::direct(key.clone()), server.addr())
                .await
                .unwrap();
            attach(&client, sessions(&client).await[0]).await;
            client.call(Request::Claim).await.unwrap();
            let mut replica = Replica::new();
            replica.sync(&client).await.unwrap();
            output(&mut replica, &client, "READY").await;
            input(&client, Uuid::new_v4(), b"write\n").await;
            output(&mut replica, &client, "COUNT=1").await;
            client
                .call(Request::Upload {
                    name: "unfinished".into(),
                    offset: 0,
                    bytes: b"private staging".to_vec(),
                    finish: false,
                })
                .await
                .unwrap();
            let mut lifecycle = client.subscribe_lifecycle();
            server.shutdown().await;
            lifecycle
                .wait_for(|state| *state == Lifecycle::Disconnected)
                .await
                .unwrap();
            client.close().await;
            assert_eq!(
                fs::read_dir(shared.path()).unwrap().count(),
                0,
                "shutdown retained an incomplete transfer in generation {generation}"
            );
            // A clean service must accept the same name after cleanup.
            let server = Server::bind(
                Network::direct(SecretKey::generate()),
                Host::new(Vec::new()).unwrap(),
                [(key.public(), Access::ALL)].into(),
                Some(Files::new(shared.path().to_owned(), CHUNK as u64).unwrap()),
            )
            .await
            .unwrap();
            let client = Client::connect(Network::direct(key.clone()), server.addr())
                .await
                .unwrap();
            let source = local.path().join("source");
            fs::write(&source, format!("generation={generation}")).unwrap();
            client.upload(&source, "unfinished").await.unwrap();
            let destination = local.path().join(format!("download-{generation}"));
            client.download("unfinished", &destination).await.unwrap();
            assert_eq!(fs::read(&source).unwrap(), fs::read(destination).unwrap());
            client.close().await;
            server.shutdown().await;
            fs::remove_file(shared.path().join("unfinished")).unwrap();
        }
    })
    .await
    .expect("scaled long-running service churn deadline");
}
