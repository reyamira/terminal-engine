use super::*;
use crate::{
    Access, Client, Host, Launch, Network, Response, SecretKey, Server,
    artifact::{Kind, Manifest},
    network,
};
use std::process::Command;

#[test]
fn transfer_rejects_unbounded_or_repeated_ranges_and_quota_is_atomic() {
    let session = terminal_engine::Session::replay(Default::default())
        .unwrap()
        .id();
    let mut transfer = Transfer {
        session,
        id: Id([0; 32]),
        size: CHUNK as u64 + 1,
        ranges: vec![
            Wanted {
                offset: 0,
                hash: Id([0; 32]),
            },
            Wanted {
                offset: CHUNK as u64,
                hash: Id([1; 32]),
            },
        ],
    };
    transfer.validate().unwrap();
    assert_eq!(transfer.bytes(), transfer.size);
    transfer.ranges[1].offset = 0;
    assert!(transfer.validate().is_err());
    transfer.ranges[1].offset = 1;
    assert!(transfer.validate().is_err());
    transfer.ranges[1].offset = CHUNK as u64;
    transfer.size = u64::MAX;
    assert!(transfer.validate().is_err());
    let used = AtomicU64::new(QUOTA - 1);
    assert!(matches!(reserve(&used, 2), Err(Error::Busy)));
    reserve(&used, 1).unwrap();
    assert!(matches!(reserve(&used, 1), Err(Error::Busy)));
}

async fn fixture() -> (Server, Client, SecretKey, Manifest) {
    let key = SecretKey::generate();
    let host = Host::new(vec![Launch {
        command: Command::new("/bin/cat"),
        options: Default::default(),
        history: None,
    }])
    .unwrap();
    let server = Server::bind(
        Network::direct(SecretKey::generate()),
        host,
        [(key.public(), Access::ALL)].into(),
        None,
    )
    .await
    .unwrap();
    let client = Client::connect(Network::direct(key.clone()), server.addr())
        .await
        .unwrap();
    let Response::Sessions(sessions) = client.call(Request::List).await.unwrap() else {
        panic!("session list")
    };
    client
        .call(Request::Attach {
            session: sessions[0],
        })
        .await
        .unwrap();
    let manifest = client.artifact_export(Kind::Checkpoint).await.unwrap();
    (server, client, key, manifest)
}

async fn admitted(client: &Client, manifest: &Manifest) -> network::Wire {
    let connection = client.connection().await.unwrap();
    let mut wire = network::open(&connection).await.unwrap();
    network::send(
        &mut wire,
        &Opening::Blobs {
            artifact_blobs: Transfer {
                session: manifest.session,
                id: manifest.id,
                size: manifest.size,
                ranges: manifest
                    .chunks
                    .iter()
                    .enumerate()
                    .map(|(index, hash)| Wanted {
                        offset: index as u64 * CHUNK as u64,
                        hash: *hash,
                    })
                    .collect(),
            },
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        network::receive::<Response>(&mut wire).await.unwrap(),
        Response::Ok
    ));
    wire
}

#[tokio::test]
async fn revoke_after_admission_prevents_payload_and_reconnect_does_not_restore_access() {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let (server, client, key, manifest) = fixture().await;
        // Admission reserves capacity but does not read private data before Get.
        let mut wire = admitted(&client, &manifest).await;
        let (writer, reader) = wire.blob_streams().unwrap();
        server.set_access(key.public(), None);
        let attempt = async {
            let hashes: Vec<u8> = manifest.chunks.iter().flat_map(|id| id.0).collect();
            let connected = iroh_blobs::get::fsm::AtConnected::new(
                tokio::time::Instant::now(),
                &mut *reader,
                &mut *writer,
                iroh_blobs::protocol::GetRequest::all(iroh_blobs::Hash::new(hashes)),
                Default::default(),
            )
            .next()
            .await
            .map_err(|error| invalid(&error.to_string()))?;
            writer
                .finish()
                .map_err(|error| invalid(&error.to_string()))?;
            let iroh_blobs::get::fsm::ConnectedNext::StartRoot(root) = connected else {
                panic!("root")
            };
            root.next()
                .concatenate_into_vec()
                .await
                .map_err(|error| invalid(&error.to_string()))?;
            Result::<()>::Ok(())
        }
        .await;
        assert!(attempt.is_err(), "revoked stream emitted a complete root");
        assert!(
            Client::connect(Network::direct(key), server.addr())
                .await
                .is_err()
        );
        drop(wire);
        client.close().await;
        server.shutdown().await;
    })
    .await
    .expect("revocation deadline");
}

#[tokio::test]
async fn cancellation_releases_bounded_transfer_capacity() {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let (server, client, key, manifest) = fixture().await;
        let mut held = Vec::new();
        for _ in 0..TRANSFERS {
            held.push(admitted(&client, &manifest).await);
        }
        let second = Client::connect(Network::direct(key), server.addr())
            .await
            .unwrap();
        second
            .call(Request::Attach {
                session: manifest.session,
            })
            .await
            .unwrap();
        let mut file = tempfile::tempfile().unwrap();
        assert!(
            second
                .download_artifact_blobs(&manifest, &mut file)
                .await
                .is_err()
        );
        assert_eq!(file.metadata().unwrap().len(), 0);
        drop(held);
        // Replacement waits for the predecessor's full server-side cleanup.
        client.reconnect().await.unwrap();
        second
            .download_artifact_blobs(&manifest, &mut file)
            .await
            .unwrap();
        client.close().await;
        second.close().await;
        server.shutdown().await;
    })
    .await
    .expect("cancellation cleanup deadline");
}
