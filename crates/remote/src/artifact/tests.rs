use super::*;

#[test]
fn ranges_reject_corruption_wrong_identity_and_unaligned_offsets() {
    let bytes = vec![13; CHUNK + 7];
    let session = terminal_engine::Session::replay(Default::default())
        .unwrap()
        .id();
    let manifest = Manifest {
        session,
        kind: Kind::Checkpoint,
        id: digest(&bytes),
        size: bytes.len() as u64,
        chunks: bytes.chunks(CHUNK).map(digest).collect(),
    };
    manifest.verify(&bytes).unwrap();
    let mut range = Range {
        id: manifest.id,
        offset: CHUNK as u64,
        bytes: bytes[CHUNK..].to_vec(),
    };
    manifest.verify_range(&range).unwrap();
    range.bytes[0] ^= 1;
    assert!(manifest.verify_range(&range).is_err());
    range.bytes[0] ^= 1;
    range.offset += 1;
    assert!(manifest.verify_range(&range).is_err());
    range.offset = CHUNK as u64;
    range.id = digest(b"different export");
    assert!(manifest.verify_range(&range).is_err());
    let mut invalid = manifest.clone();
    invalid.size = u64::MAX;
    assert!(invalid.validate().is_err());
    invalid = manifest;
    invalid.chunks.pop();
    assert!(invalid.validate().is_err());
}

#[tokio::test]
async fn public_download_resumes_and_repairs_partial_recording_after_reconnect() {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        use crate::{Access, Host, Launch, Network, SecretKey, Server};
        use std::io::{Read, Seek, Write};
        let key = SecretKey::generate();
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "printf '%070000d' 0"]);
        let host = Host::with_recording(vec![Launch {
            command,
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
        let session = sessions[0];
        client.call(Request::Attach { session }).await.unwrap();
        let mut request = Request::Sync { since: None };
        loop {
            let Response::Update(update) = client.call(request).await.unwrap() else {
                panic!("session update")
            };
            if update.drained {
                break;
            }
            request = Request::Watch {
                since: update.cursor,
            };
        }
        let manifest = client.artifact_export(Kind::Recording).await.unwrap();
        assert!(manifest.size > 2 * CHUNK as u64);
        let first = client.artifact_range(&manifest, 0).await.unwrap();
        let destination = tempfile::NamedTempFile::new().unwrap();
        let mut append = std::fs::File::options()
            .read(true)
            .append(true)
            .open(destination.path())
            .unwrap();
        append.write_all(b"damaged prefix").unwrap();
        assert!(matches!(
            client.download_artifact(&manifest, &mut append).await,
            Err(Error::Invalid(_))
        ));
        assert_eq!(
            std::fs::read(destination.path()).unwrap(),
            b"damaged prefix"
        );
        let mut partial = tempfile::tempfile().unwrap();
        partial.write_all(&first.bytes).unwrap();
        partial.write_all(&vec![0; CHUNK]).unwrap();
        client.close().await;
        let resumed = Client::connect(Network::direct(key), server.addr())
            .await
            .unwrap();
        resumed.call(Request::Attach { session }).await.unwrap();
        resumed
            .download_artifact(&manifest, &mut partial)
            .await
            .unwrap();
        partial.rewind().unwrap();
        let mut complete = Vec::new();
        partial.read_to_end(&mut complete).unwrap();
        manifest.verify(&complete).unwrap();
        let recording = terminal_engine::recording::Recording::from_json(&complete).unwrap();
        assert!(recording.events().iter().any(|event| matches!(
            &event.kind, terminal_engine::recording::Event::Output { bytes } if !bytes.is_empty()
        )));
        resumed.close().await;
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn command_history_does_not_enable_output_recording() {
    use crate::{Access, Host, Launch, SecretKey, Uuid};
    let host = Host::new(vec![Launch {
        command: std::process::Command::new("/bin/true"),
        options: Default::default(),
        history: Some(Default::default()),
    }])
    .unwrap();
    let connection = Uuid::new_v4();
    let peer = SecretKey::generate().public();
    let Response::Sessions(sessions) = host
        .call(connection, peer, Access::ALL, Request::List)
        .await
        .unwrap()
    else {
        panic!("session list")
    };
    host.call(
        connection,
        peer,
        Access::ALL,
        Request::Attach {
            session: sessions[0],
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        host.call(connection, peer, Access::ALL, Request::Export { kind: Kind::Recording }).await,
        Err(Error::Invalid(message)) if message == "recording capture is disabled"
    ));
    host.disconnect(connection).await;
}
