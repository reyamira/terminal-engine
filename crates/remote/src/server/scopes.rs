use super::*;
use crate::{Change, Launch, SecretKey, device};
use std::{path::Path, process::Command};
use tokio::time::timeout;

async fn server(peer: EndpointId, root: Option<&Path>) -> Server {
    Server::bind(
        Network::direct(SecretKey::generate()),
        Host::new(
            (0..2)
                .map(|_| Launch {
                    command: Command::new("/bin/cat"),
                    options: Default::default(),
                    history: Some(Default::default()),
                })
                .collect(),
        )
        .unwrap(),
        HashMap::from([(peer, Access::ALL)]),
        root.map(|root| Files::new(root.to_owned(), 1024).unwrap()),
    )
    .await
    .unwrap()
}

async fn connect(
    server: &Server,
    secret: SecretKey,
) -> (iroh::Endpoint, Connection, network::Wire) {
    let endpoint = Network::direct(secret).bind().await.unwrap();
    let connection = network::dial(&endpoint, server.addr()).await.unwrap();
    let wire = network::open(&connection).await.unwrap();
    (endpoint, connection, wire)
}

async fn call(wire: &mut network::Wire, request: Request) -> Response {
    network::send(wire, &request).await.unwrap();
    timeout(Duration::from_secs(2), network::receive(wire))
        .await
        .unwrap()
        .unwrap()
}

async fn auxiliary(connection: &Connection, request: Request) -> Response {
    let mut wire = network::open(connection).await.unwrap();
    call(&mut wire, request).await
}

fn scoped(session: SessionId, expires: Option<u64>) -> device::Grant {
    device::Grant {
        access: Access::ALL,
        session: Some(session),
        expires,
    }
}

#[tokio::test]
async fn scoped_peers_cannot_enumerate_attach_or_read_files_outside_the_grant() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("private"), b"not shared").unwrap();
    let key = SecretKey::generate();
    let server = server(key.public(), Some(root.path())).await;
    let sessions = server.sessions().await.unwrap();
    let allowed = sessions[0];
    server.set_grant(key.public(), Some(scoped(allowed, None)));
    let (endpoint, connection, mut wire) = connect(&server, key).await;
    let Response::Sessions(visible) = call(&mut wire, Request::List).await else {
        panic!("expected session list")
    };
    assert_eq!(visible, [allowed]);
    assert!(matches!(
        call(&mut wire, Request::Attach { session: allowed }).await,
        Response::Attached(id) if id == allowed
    ));
    let unknown = serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap();
    for session in [sessions[1], unknown] {
        assert!(matches!(
            call(&mut wire, Request::Attach { session }).await,
            Response::Failure(_)
        ));
    }
    let Response::Update(update) = call(&mut wire, Request::Sync { since: None }).await else {
        panic!("expected current attachment")
    };
    assert_eq!(update.cursor.session, allowed);
    assert!(matches!(
        auxiliary(
            &connection,
            Request::Download {
                name: "private".into(),
                offset: 0
            }
        )
        .await,
        Response::Failure(_)
    ));
    assert!(matches!(
        auxiliary(
            &connection,
            Request::Upload {
                name: "new".into(),
                offset: 0,
                bytes: b"forbidden".to_vec(),
                finish: true,
            }
        )
        .await,
        Response::Failure(_)
    ));
    assert!(!root.path().join("new").exists());
    assert_eq!(
        std::fs::read(root.path().join("private")).unwrap(),
        b"not shared"
    );
    let active = server.active();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].session, Some(allowed));
    assert_eq!(active[0].scope, Some(allowed));
    connection.close(0u32.into(), b"done");
    endpoint.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn expired_grants_and_unknown_authenticated_keys_never_admit_commands() {
    let key = SecretKey::generate();
    let server = server(key.public(), None).await;
    let session = server.sessions().await.unwrap()[0];
    server.set_grant(key.public(), Some(scoped(session, Some(device::now()))));
    for secret in [key, SecretKey::generate()] {
        let endpoint = Network::direct(secret).bind().await.unwrap();
        let result = async {
            let connection = network::dial(&endpoint, server.addr()).await?;
            let mut wire = network::open(&connection).await?;
            network::send(&mut wire, &Request::List).await?;
            network::receive::<Response>(&mut wire).await
        };
        assert!(
            timeout(Duration::from_secs(2), result)
                .await
                .unwrap()
                .is_err()
        );
        endpoint.close().await;
    }
    assert!(server.active().is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn revocation_and_immediate_reapproval_close_existing_streams_and_release_writer() {
    let key = SecretKey::generate();
    let server = server(key.public(), None).await;
    let session = server.sessions().await.unwrap()[0];
    let (endpoint, connection, mut wire) = connect(&server, key.clone()).await;
    call(&mut wire, Request::Attach { session }).await;
    assert!(matches!(
        call(&mut wire, Request::Claim).await,
        Response::Ok
    ));
    let Response::Update(update) = call(&mut wire, Request::Sync { since: None }).await else {
        panic!("expected update")
    };
    let mut watch = network::open(&connection).await.unwrap();
    network::send(
        &mut watch,
        &Request::Watch {
            since: update.cursor,
        },
    )
    .await
    .unwrap();
    server.set_grant(key.public(), None);
    server.set_grant(key.public(), Some(scoped(session, None)));
    timeout(Duration::from_secs(2), connection.closed())
        .await
        .unwrap();
    assert!(network::receive::<Response>(&mut watch).await.is_err());
    assert!(network::send(&mut wire, &Request::Claim).await.is_err());
    // A new admission receives the new grant and can acquire the old writer's lease.
    let (replacement_endpoint, replacement, mut replacement_wire) =
        connect(&server, key.clone()).await;
    call(&mut replacement_wire, Request::Attach { session }).await;
    assert!(matches!(
        call(&mut replacement_wire, Request::Claim).await,
        Response::Ok
    ));
    let mut reduced = scoped(session, None);
    reduced.access = Access::READ_ONLY;
    server.set_grant(key.public(), Some(reduced));
    timeout(Duration::from_secs(2), replacement.closed())
        .await
        .unwrap();
    let changed = network::dial(&replacement_endpoint, server.addr())
        .await
        .unwrap();
    let mut changed_wire = network::open(&changed).await.unwrap();
    call(&mut changed_wire, Request::Attach { session }).await;
    assert!(matches!(
        call(&mut changed_wire, Request::Claim).await,
        Response::Failure(_)
    ));
    assert_eq!(server.active().len(), 1);
    let id = server.active()[0].id;
    assert!(server.disconnect(id));
    timeout(Duration::from_secs(2), changed.closed())
        .await
        .unwrap();
    assert!(!server.disconnect(Uuid::new_v4()));
    endpoint.close().await;
    replacement_endpoint.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn grant_expiry_closes_an_idle_watch_without_another_command() {
    let key = SecretKey::generate();
    let server = server(key.public(), None).await;
    let session = server.sessions().await.unwrap()[0];
    server.set_grant(key.public(), Some(scoped(session, Some(device::now() + 2))));
    let (endpoint, connection, mut wire) = connect(&server, key).await;
    call(&mut wire, Request::Attach { session }).await;
    let Response::Update(update) = call(&mut wire, Request::Sync { since: None }).await else {
        panic!("expected update")
    };
    let mut watch = network::open(&connection).await.unwrap();
    network::send(
        &mut watch,
        &Request::Watch {
            since: update.cursor,
        },
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(3), connection.closed())
        .await
        .unwrap();
    assert!(network::receive::<Response>(&mut watch).await.is_err());
    assert!(server.active().is_empty());
    endpoint.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn limited_sync_and_watch_never_return_retained_journal_deltas() {
    let key = SecretKey::generate();
    let server = server(key.public(), None).await;
    let session = server.sessions().await.unwrap()[0];
    let mut grant = scoped(session, None);
    grant.access.history = false;
    server.set_grant(key.public(), Some(grant));
    let (endpoint, connection, mut wire) = connect(&server, key).await;
    call(&mut wire, Request::Attach { session }).await;
    call(&mut wire, Request::Claim).await;
    let Response::Update(initial) = call(&mut wire, Request::Sync { since: None }).await else {
        panic!("expected update")
    };
    call(
        &mut wire,
        Request::Resize {
            columns: 90,
            rows: 20,
        },
    )
    .await;
    for response in [
        call(
            &mut wire,
            Request::Sync {
                since: Some(initial.cursor),
            },
        )
        .await,
        auxiliary(
            &connection,
            Request::Watch {
                since: initial.cursor,
            },
        )
        .await,
    ] {
        let Response::Update(update) = response else {
            panic!("expected view update")
        };
        assert!(matches!(update.change, Change::Full(_)));
        assert_eq!(update.cursor.session, session);
    }
    assert!(matches!(
        call(&mut wire, Request::Checkpoint).await,
        Response::Failure(_)
    ));
    assert!(matches!(
        call(
            &mut wire,
            Request::History {
                after: None,
                limit: 1
            }
        )
        .await,
        Response::Failure(_)
    ));
    connection.close(0u32.into(), b"done");
    endpoint.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn shared_endpoint_routes_only_authenticated_pairing_connections_without_a_grant() {
    let discovery = device::discovery::Discovery::default();
    let endpoint = Network::direct(SecretKey::generate())
        .bind_device(&discovery)
        .await
        .unwrap();
    let (pair, mut received) = tokio::sync::mpsc::channel(1);
    let server = Server::on_endpoint(
        endpoint,
        Host::new(Vec::new()).unwrap(),
        HashMap::new(),
        None,
        pair,
    );
    assert!(server.sessions().await.unwrap().is_empty());
    let key = SecretKey::generate();
    let peer = Network::direct(key.clone())
        .bind_device(&device::discovery::Discovery::default())
        .await
        .unwrap();
    let connection = timeout(
        Duration::from_secs(2),
        peer.connect(server.addr(), device::PAIR_ALPN),
    )
    .await
    .unwrap()
    .unwrap();
    let accepted = timeout(Duration::from_secs(2), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(accepted.remote_id(), key.public());
    assert_eq!(accepted.alpn(), device::PAIR_ALPN);
    assert_eq!(connection.remote_id(), server.addr().id);
    assert!(server.active().is_empty());
    accepted.close(0u32.into(), b"done");
    if let Ok(terminal) = network::dial(&peer, server.addr()).await {
        timeout(Duration::from_secs(2), terminal.closed())
            .await
            .unwrap();
    }
    assert!(received.try_recv().is_err());
    peer.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn distant_expiry_cannot_overflow_the_connection_deadline() {
    let grant = Grant {
        expires: Some(u64::MAX),
        ..Grant::unlimited(Access::READ_ONLY)
    };
    assert!(grant.valid());
    assert!(
        timeout(Duration::from_millis(1), grant.expired())
            .await
            .is_err()
    );
}
