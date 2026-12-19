#![cfg(feature = "device")]

use std::{sync::Arc, time::Duration};
use terminal_engine_remote::{
    Access, Client, EndpointAddr, Error, Host, InputStatus, Network, Replica, Request, Response,
    SecretKey, SessionId, Uuid,
    device::{Config, Control, Device, DeviceClient, Grant, Identity, registry},
    read_key,
};

fn identity(access: Access, session: Option<SessionId>) -> Identity {
    Identity {
        name: "test".into(),
        grant: Grant {
            access,
            session,
            expires: None,
        },
    }
}

async fn remote(owner: &DeviceClient, addr: &EndpointAddr, grant: Identity) -> Client {
    let key = SecretKey::generate();
    owner
        .call(Control::SetDevice {
            id: key.public(),
            identity: grant,
        })
        .await
        .unwrap();
    Client::connect(Network::direct(key), addr.clone())
        .await
        .unwrap()
}

async fn sessions(client: &Client) -> Vec<SessionId> {
    let Response::Sessions(ids) = client.call(Request::List).await.unwrap() else {
        panic!("expected sessions")
    };
    ids
}

#[tokio::test]
async fn independent_apps_publish_to_one_device_and_lose_only_their_own_routes() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("device");
        registry::initialize(&dir).unwrap();
        let node = Device::start(
            &dir,
            Config {
                commands: vec![vec!["/bin/cat".into()]],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let endpoint = node.local_addr().clone();
        let owner = DeviceClient::new(endpoint.clone(), read_key(&dir.join("owner.key")).unwrap())
            .await
            .unwrap();
        let a = DeviceClient::new(endpoint.clone(), SecretKey::generate())
            .await
            .unwrap();
        let b = DeviceClient::new(endpoint, SecretKey::generate())
            .await
            .unwrap();
        let status = owner.call(Control::Status).await.unwrap();
        let addr: EndpointAddr = serde_json::from_value(status["address"].clone()).unwrap();
        assert_eq!(addr.id, node.id());
        let writer = remote(&owner, &addr, identity(Access::ALL, None)).await;
        let native = sessions(&writer).await[0];
        let commands = [vec!["/bin/cat".into()], vec!["/bin/cat".into()]];
        let first = Arc::new(Host::from_commands(&commands, Default::default()).unwrap());
        let second = Arc::new(Host::from_commands(&commands[..1], Default::default()).unwrap());
        let available = a.publishable_sessions(&first).await.unwrap();
        let one = available[0];
        let private = available[1];
        let two = b.publishable_sessions(&second).await.unwrap()[0];
        owner
            .call(Control::SetApp {
                id: a.id(),
                identity: identity(Access::ALL, None),
            })
            .await
            .unwrap();
        assert!(matches!(
            a.publish(first.clone(), vec![one]).await,
            Err(Error::Denied)
        ));
        owner.call(Control::RevokeApp { id: a.id() }).await.unwrap();
        let approve = Control::SetPublisher {
            id: a.id(),
            identity: identity(Access::ALL, Some(one)),
        };
        let mut expired = identity(Access::ALL, None);
        expired.grant.expires = Some(0);
        assert!(matches!(
            owner
                .call(Control::SetPublisher {
                    id: a.id(),
                    identity: expired
                })
                .await,
            Err(Error::Denied)
        ));
        assert!(matches!(
            owner
                .call(Control::SetPublisher {
                    id: writer.id(),
                    identity: identity(Access::ALL, None)
                })
                .await,
            Err(Error::Denied)
        ));
        owner.call(approve.clone()).await.unwrap();
        owner
            .call(Control::SetPublisher {
                id: b.id(),
                identity: identity(Access::READ_ONLY, None),
            })
            .await
            .unwrap();
        assert!(matches!(a.call(Control::Hosts).await, Err(Error::Denied)));
        assert!(matches!(
            a.publish(first.clone(), vec![one, private]).await,
            Err(Error::Denied)
        ));
        let first_publication = a.publish(first.clone(), vec![one]).await.unwrap();
        assert!(matches!(
            b.publish(first.clone(), vec![one]).await,
            Err(Error::Denied)
        ));
        let second_publication = b.publish(second.clone(), vec![two]).await.unwrap();
        assert!(matches!(
            b.publish(first.clone(), vec![private]).await,
            Err(Error::Denied)
        ));
        let status = owner.call(Control::Status).await.unwrap();
        assert_eq!(
            status["publications"][a.id().to_string()],
            serde_json::json!([one])
        );
        assert_eq!(
            status["publications"][b.id().to_string()],
            serde_json::json!([two])
        );
        let mut expected = [native, one, two];
        expected.sort_unstable();
        assert_eq!(sessions(&writer).await, expected);
        assert!(
            writer
                .call(Request::Attach { session: private })
                .await
                .is_err()
        );

        let scoped = remote(&owner, &addr, identity(Access::ALL, Some(one))).await;
        assert_eq!(sessions(&scoped).await, [one]);
        assert!(scoped.call(Request::Attach { session: two }).await.is_err());
        scoped.call(Request::Attach { session: one }).await.unwrap();
        scoped.call(Request::Claim).await.unwrap();
        writer.call(Request::Attach { session: one }).await.unwrap();
        assert!(matches!(
            writer.call(Request::Claim).await,
            Err(Error::WriterOwned)
        ));
        let mut replica = Replica::new();
        replica.sync(&writer).await.unwrap();
        let (watched, resized) = tokio::join!(
            replica.watch(&writer),
            scoped.call(Request::Resize {
                columns: 95,
                rows: 24
            })
        );
        resized.unwrap();
        watched.unwrap();
        assert_eq!(replica.session().unwrap().info().columns, 95);
        // Collaboration uses reverse independent streams too, not the publisher's
        // ordered command stream. The host transfers the actual writer lease.
        let controller = scoped.collaboration().await.unwrap();
        let participant = writer.collaboration().await.unwrap();
        let (changed, requested) = tokio::join!(
            scoped.watch_collaboration(Some(controller.cursor)),
            writer.collaborate(terminal_engine_remote::collaboration::Command::RequestControl),
        );
        assert_eq!(changed.unwrap().cursor.session, one);
        let request = requested.unwrap().requests[0].id;
        let approved = scoped
            .collaborate(
                terminal_engine_remote::collaboration::Command::DecideControl {
                    request,
                    approve: true,
                },
            )
            .await
            .unwrap();
        assert_eq!(approved.writer, Some(participant.you));
        assert!(
            scoped
                .call(Request::Resize {
                    columns: 96,
                    rows: 24
                })
                .await
                .is_err()
        );
        writer
            .collaborate(terminal_engine_remote::collaboration::Command::Handoff {
                participant: controller.you,
            })
            .await
            .unwrap();
        scoped.call(Request::Release).await.unwrap();
        writer.call(Request::Claim).await.unwrap();
        // Switching providers must release the previous lease before the reply.
        writer.call(Request::Attach { session: two }).await.unwrap();
        scoped.call(Request::Claim).await.unwrap();
        assert!(matches!(
            writer.call(Request::Claim).await,
            Err(Error::Denied)
        ));
        assert!(writer.call(Request::Checkpoint).await.is_err());
        let mut other = Replica::new();
        other.sync(&writer).await.unwrap();
        assert_eq!(other.cursor().unwrap().session, two);
        let since = replica.cursor().unwrap();
        let (blocked, revoked) = tokio::join!(
            scoped.call(Request::Watch { since }),
            owner.call(Control::RevokeApp { id: a.id() })
        );
        revoked.unwrap();
        first_publication.stopped().await;
        assert!(blocked.is_err());
        assert!(!sessions(&writer).await.contains(&one));
        other.sync(&writer).await.unwrap();
        assert_eq!(other.cursor().unwrap().session, two);
        // Retain the original PTY owner. Its old lease must no longer exclude a writer.
        owner.call(approve).await.unwrap();
        let again = a.publish(first.clone(), vec![one]).await.unwrap();
        writer.call(Request::Attach { session: one }).await.unwrap();
        writer.call(Request::Claim).await.unwrap();
        let id = Uuid::new_v4();
        let Response::Input(InputStatus::Accepted { receipt, .. }) = writer
            .call(Request::Input {
                id,
                bytes: b"hello\n".to_vec(),
            })
            .await
            .unwrap()
        else {
            panic!("expected input")
        };
        assert_eq!(receipt.session_id, one);
        second_publication.shutdown().await.unwrap();
        assert!(!sessions(&writer).await.contains(&two));
        assert!(matches!(
            writer.call(Request::Receipt { id }).await.unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));
        writer
            .call(Request::Attach { session: native })
            .await
            .unwrap();
        writer.call(Request::Claim).await.unwrap();
        again.shutdown().await.unwrap();
        assert_eq!(sessions(&writer).await, [native]);
        writer.call(Request::Release).await.unwrap();
        scoped.close().await;
        writer.close().await;
        a.close().await;
        b.close().await;
        owner.close().await;
        node.shutdown().await.unwrap();
    })
    .await
    .expect("provider loopback deadline");
}

#[tokio::test]
async fn published_control_limits_survive_reattach_and_idle_detach() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("device");
        registry::initialize(&dir).unwrap();
        let node = Device::start(&dir, Config::default()).await.unwrap();
        let owner = DeviceClient::new(
            node.local_addr().clone(),
            read_key(&dir.join("owner.key")).unwrap(),
        )
        .await
        .unwrap();
        let publisher = DeviceClient::new(node.local_addr().clone(), SecretKey::generate())
            .await
            .unwrap();
        let host = Arc::new(
            Host::from_commands(
                &[vec!["/bin/cat".into()], vec!["/bin/cat".into()]],
                Default::default(),
            )
            .unwrap(),
        );
        let available = publisher.publishable_sessions(&host).await.unwrap();
        let session = available[0];
        owner
            .call(Control::SetPublisher {
                id: publisher.id(),
                identity: identity(Access::ALL, Some(session)),
            })
            .await
            .unwrap();
        let publication = publisher.publish(host, vec![session]).await.unwrap();
        let status = owner.call(Control::Status).await.unwrap();
        let addr = serde_json::from_value(status["address"].clone()).unwrap();
        let reader = remote(&owner, &addr, identity(Access::ALL, None)).await;
        let writer = remote(&owner, &addr, identity(Access::ALL, None)).await;
        for (client, write) in [(&reader, false), (&writer, true)] {
            client
                .call(Request::AttachControlled {
                    session,
                    write,
                    expires: None,
                })
                .await
                .unwrap();
        }
        let observer = reader.collaboration().await.unwrap();
        assert!(
            !observer
                .participants
                .iter()
                .find(|p| p.id == observer.you)
                .unwrap()
                .can_control
        );
        assert!(matches!(
            reader.call(Request::Claim).await,
            Err(Error::Denied)
        ));
        writer.call(Request::Claim).await.unwrap();
        assert!(
            writer
                .collaborate(terminal_engine_remote::collaboration::Command::Handoff {
                    participant: observer.you,
                })
                .await
                .is_err()
        );
        reader
            .call(Request::AttachControlled {
                session,
                write: true,
                expires: None,
            })
            .await
            .unwrap();
        assert!(matches!(
            reader.call(Request::Claim).await,
            Err(Error::Denied)
        ));
        assert!(matches!(
            writer.call(Request::DetachIdle).await.unwrap(),
            Response::Attached(id) if id == session
        ));
        writer.call(Request::Release).await.unwrap();
        assert!(matches!(
            writer.call(Request::DetachIdle).await.unwrap(),
            Response::Ok
        ));
        assert!(writer.collaboration().await.is_err());
        writer
            .call(Request::AttachControlled {
                session,
                write: true,
                expires: Some(0),
            })
            .await
            .unwrap();
        assert!(writer.call(Request::Claim).await.is_err());
        assert!(
            writer
                .call(Request::AttachControlled {
                    session: available[1],
                    write: true,
                    expires: None,
                })
                .await
                .is_err()
        );
        assert_eq!(
            writer.collaboration().await.unwrap().cursor.session,
            session
        );
        reader.close().await;
        writer.close().await;
        publication.shutdown().await.unwrap();
        publisher.close().await;
        owner.close().await;
        node.shutdown().await.unwrap();
    })
    .await
    .expect("published control deadline");
}

#[tokio::test]
async fn semantic_subscription_through_publisher_keeps_commands_independent_and_enforces_history() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("device");
        registry::initialize(&dir).unwrap();
        let node = Device::start(&dir, Config::default()).await.unwrap();
        let owner = DeviceClient::new(node.local_addr().clone(), read_key(&dir.join("owner.key")).unwrap()).await.unwrap();
        let app = DeviceClient::new(node.local_addr().clone(), SecretKey::generate()).await.unwrap();
        let host = Arc::new(Host::with_semantic_history(vec![terminal_engine_remote::Launch {
            command: std::process::Command::new("/bin/cat"),
            options: Default::default(),
            history: None,
        }], 64).unwrap());
        let session = app.publishable_sessions(&host).await.unwrap()[0];
        owner.call(Control::SetPublisher { id: app.id(), identity: identity(Access::ALL, Some(session)) }).await.unwrap();
        let publication = app.publish(host.clone(), vec![session]).await.unwrap();
        let status = owner.call(Control::Status).await.unwrap();
        let addr: EndpointAddr = serde_json::from_value(status["address"].clone()).unwrap();
        let client = remote(&owner, &addr, identity(Access::ALL, Some(session))).await;
        client.call(Request::Attach { session }).await.unwrap();
        client.call(Request::Claim).await.unwrap();
        let mut subscription = client.subscribe_semantic(None).await.unwrap();
        assert_eq!(subscription.next().await.unwrap().cursor.session, session);
        let (page, input) = tokio::join!(subscription.next(), client.call(Request::Input {
            id: Uuid::new_v4(),
            bytes: b"\x1b]2;publisher-semantic-marker\x07\n".to_vec(),
        }));
        input.unwrap();
        let mut page = page.unwrap();
        while !page.timeline.entries.iter().any(|entry| matches!(
            &entry.event,
            terminal_engine::SemanticEvent::Title(Some(title)) if title.text == "publisher-semantic-marker"
        )) {
            page = subscription.next().await.unwrap();
        }
        {
            let pending = subscription.next();
            tokio::pin!(pending);
            tokio::select! {
                biased;
                result = &mut pending => panic!("idle publisher watch completed: {result:?}"),
                result = client.call(Request::Release) => { result.unwrap(); }
            }
            owner.call(Control::SetPublisher { id: app.id(), identity: identity(Access::READ_ONLY, Some(session)) }).await.unwrap();
            assert!(pending.await.is_err());
        }
        client.close().await;
        publication.shutdown().await.unwrap();
        let publication = app.publish(host, vec![session]).await.unwrap();
        let client = remote(&owner, &addr, identity(Access::ALL, Some(session))).await;
        client.call(Request::Attach { session }).await.unwrap();
        assert!(client.call(Request::SemanticWatch { since: None }).await.is_err());
        client.close().await;
        publication.shutdown().await.unwrap();
        app.close().await;
        owner.close().await;
        node.shutdown().await.unwrap();
    }).await.expect("semantic publisher deadline");
}
