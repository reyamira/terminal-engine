use std::{os::unix::fs::PermissionsExt, process::Command, time::Duration};
use terminal_engine_remote::{
    Access, Change, Client, Host, Launch, Network, Replica, Request, Response, SecretKey, Server,
    generate_key, read_key,
};

#[test]
fn key_files_are_private_and_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("key");
    let id = generate_key(&path).unwrap();
    assert!(generate_key(&path).is_err());
    assert_eq!(read_key(&path).unwrap().public(), id);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(read_key(&path).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let linked = dir.path().join("linked-key");
    std::fs::hard_link(&path, &linked).unwrap();
    assert!(read_key(&path).is_err());
    assert!(read_key(&linked).is_err());
    std::fs::remove_file(&linked).unwrap();
    assert_eq!(read_key(&path).unwrap().public(), id);
    std::os::unix::fs::symlink(&path, &linked).unwrap();
    assert!(read_key(&linked).is_err());
}

#[tokio::test]
async fn revocation_closes_live_writer_and_replica_recovers_from_a_gap() {
    tokio::time::timeout(Duration::from_secs(15), exercise())
        .await
        .unwrap()
        .unwrap();
}

async fn exercise() -> Result<(), Box<dyn std::error::Error>> {
    let writer = SecretKey::generate();
    let reader = SecretKey::generate();
    let host = Host::new(vec![Launch {
        command: Command::new("/bin/cat"),
        options: Default::default(),
        history: Some(Default::default()),
    }])?;
    let peers = [
        (writer.public(), Access::ALL),
        (reader.public(), Access::READ_ONLY),
    ]
    .into();
    let server = Server::bind(Network::direct(SecretKey::generate()), host, peers, None).await?;
    let client = Client::connect(Network::direct(writer.clone()), server.addr()).await?;
    let observer = Client::connect(Network::direct(reader.clone()), server.addr()).await?;
    let Response::Sessions(ids) = client.call(Request::List).await? else {
        panic!("expected session list")
    };
    let session = ids[0];
    for c in [&client, &observer] {
        c.call(Request::Attach { session }).await?;
    }
    client.call(Request::Claim).await?;
    assert!(observer.call(Request::Checkpoint).await.is_err());
    assert!(
        observer
            .call(Request::History {
                after: None,
                limit: 1
            })
            .await
            .is_err()
    );
    assert!(
        observer
            .call(Request::Resize {
                columns: 100,
                rows: 20
            })
            .await
            .is_err()
    );
    let mut replica = Replica::new();
    replica.sync(&observer).await?;
    let since = replica.cursor().unwrap();
    client
        .call(Request::Resize {
            columns: 92,
            rows: 20,
        })
        .await?;
    let Response::Update(update) = observer.call(Request::Watch { since }).await? else {
        panic!("expected resize")
    };
    assert!(matches!(update.change, Change::Delta(_)));
    replica.apply(update.clone())?;
    assert_eq!(replica.session()?.info().columns, 92);
    assert!(replica.apply(update).is_err());
    assert!(replica.cursor().is_none());
    replica.sync(&observer).await?;
    assert_eq!(replica.session()?.info().rows, 20);
    server.set_access(writer.public(), None);
    assert!(client.call(Request::List).await.is_err());
    assert!(observer.call(Request::Claim).await.is_err());
    server.set_access(reader.public(), Some(Access::ALL));
    observer.reconnect().await?;
    observer.call(Request::Claim).await?;
    let Response::Checkpoint(bytes) = observer.call(Request::Checkpoint).await? else {
        panic!("expected archived checkpoint")
    };
    let saved =
        terminal_engine::persistence::RecoveredSnapshot::decode(&bytes, None, &Default::default())?;
    assert_eq!(saved.metadata().source_session_id, session);
    assert_eq!(saved.restore(Default::default())?.info().columns, 92);
    observer.close().await;
    client.close().await;
    server.shutdown().await;
    Ok(())
}
