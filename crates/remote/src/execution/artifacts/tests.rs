use super::*;
use crate::execution::transport::testing::{Peer, operation};
use std::{
    io::{Read, Seek, Write},
    sync::atomic::Ordering,
};

async fn artifact_peer() -> (Peer, ArtifactManifest) {
    let mut export =
        operation("head -c 150000 /dev/zero > \"$TERMINAL_ENGINE_ARTIFACT_DIR/result\"");
    export.artifacts.insert("result".into(), "result".into());
    let peer = Peer::start(&[("export", export)]).await;
    let command = Command::new("export", 1);
    peer.client.submit(command.clone()).await.unwrap();
    assert_eq!(
        peer.client
            .wait(command.id, Duration::from_secs(1))
            .await
            .unwrap()
            .status,
        Status::Succeeded
    );
    let manifest = peer
        .client
        .artifact_manifest(command.id, "result")
        .await
        .unwrap();
    (peer, manifest)
}

#[tokio::test]
async fn execution_artifact_resumes_interrupted_and_corrupt_local_ranges() {
    let (peer, manifest) = artifact_peer().await;
    let mut file = tempfile::tempfile().unwrap();
    peer.behavior.store(1, Ordering::SeqCst);
    assert!(
        peer.client
            .download_artifact(
                &manifest,
                &mut file,
                Instant::now() + Duration::from_secs(2),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert_eq!(file.metadata().unwrap().len(), ARTIFACT_CHUNK as u64);
    // The interrupted first range is now corrupt, and an incomplete second range
    // plus trailing bytes must not survive a successful explicit resume.
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(&[1]).unwrap();
    file.set_len(manifest.artifact.size + 20).unwrap();
    file.seek(SeekFrom::Start(ARTIFACT_CHUNK as u64)).unwrap();
    file.write_all(&[2]).unwrap();
    peer.behavior.store(0, Ordering::SeqCst);
    let client = peer.reconnect().await;
    client
        .download_artifact(
            &manifest,
            &mut file,
            Instant::now() + Duration::from_secs(2),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes.len() as u64, manifest.artifact.size);
    assert_eq!(digest(&bytes), manifest.artifact.digest);
    assert!(bytes.iter().all(|byte| *byte == 0));
    assert_eq!(client.last_sequence().await.unwrap(), 1);
    peer.shutdown().await;
}

#[tokio::test]
async fn execution_artifact_rejects_corrupt_wire_data_and_revoked_cached_reads() {
    let (peer, manifest) = artifact_peer().await;
    let mut file = tempfile::tempfile().unwrap();
    peer.behavior.store(2, Ordering::SeqCst);
    assert!(matches!(
        peer.client
            .download_artifact(
                &manifest,
                &mut file,
                Instant::now() + Duration::from_secs(2),
                &CancellationToken::new()
            )
            .await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(file.metadata().unwrap().len(), 0);
    peer.behavior.store(0, Ordering::SeqCst);
    peer.client
        .download_artifact(
            &manifest,
            &mut file,
            Instant::now() + Duration::from_secs(2),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        peer.client
            .download_artifact(
                &manifest,
                &mut file,
                Instant::now() + Duration::from_secs(1),
                &cancel
            )
            .await
            .is_err()
    );
    assert_eq!(file.metadata().unwrap().len(), manifest.artifact.size);
    peer.server
        .service()
        .set_grant(
            peer.device.id(),
            Grant {
                operations: ["export".into()].into_iter().collect(),
                artifacts: false,
                ..Grant::default()
            },
        )
        .unwrap();
    // The bytes already exist locally, but the current artifact grant is required.
    assert!(matches!(
        peer.client
            .download_artifact(
                &manifest,
                &mut file,
                Instant::now() + Duration::from_secs(1),
                &CancellationToken::new()
            )
            .await,
        Err(Error::Denied)
    ));
    peer.shutdown().await;
}

#[tokio::test]
async fn execution_artifact_empty_files_and_owner_checks_remain_explicit() {
    let mut export = operation(": > \"$TERMINAL_ENGINE_ARTIFACT_DIR/empty\"");
    export.artifacts.insert("empty".into(), "empty".into());
    let peer = Peer::start(&[("export", export)]).await;
    let command = Command::new("export", 1);
    peer.client.submit(command.clone()).await.unwrap();
    peer.client
        .wait(command.id, Duration::from_secs(1))
        .await
        .unwrap();
    let manifest = peer
        .client
        .artifact_manifest(command.id, "empty")
        .await
        .unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"old bytes").unwrap();
    peer.client
        .download_artifact(
            &manifest,
            &mut file,
            Instant::now() + Duration::from_secs(1),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(file.metadata().unwrap().len(), 0);
    let stranger = crate::Network::direct(crate::SecretKey::generate())
        .bind_execution()
        .await
        .unwrap();
    peer.server
        .service()
        .set_grant(
            stranger.id(),
            Grant {
                operations: ["export".into()].into_iter().collect(),
                artifacts: true,
                ..Grant::default()
            },
        )
        .unwrap();
    let port = peer
        .host
        .bound_sockets()
        .into_iter()
        .find(|address| address.is_ipv4())
        .unwrap()
        .port();
    let address = crate::EndpointAddr::from(peer.host.id())
        .with_ip_addr((std::net::Ipv4Addr::LOCALHOST, port).into());
    let other = Client::connect(&stranger, address).await.unwrap();
    assert!(matches!(
        other.artifact_manifest(command.id, "empty").await,
        Err(Error::Denied)
    ));
    stranger.close().await;
    peer.shutdown().await;
}
