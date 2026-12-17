use super::*;
use crate::collaboration::{Command as CollaborationCommand, EventKind, Point};
use crate::{Access, Client, Host, InputStatus, Launch, Request, Response, Server, Uuid};
use std::{collections::HashMap, process::Command};

#[tokio::test]
async fn collaboration_control_presence_and_revocation_use_real_transport() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let first_key = SecretKey::generate();
        let second_key = SecretKey::generate();
        let observer_key = SecretKey::generate();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            Host::new(vec![Launch {
                command: Command::new("/bin/cat"),
                options: Default::default(),
                history: None,
            }])
            .unwrap(),
            HashMap::from([
                (first_key.public(), Access::ALL),
                (second_key.public(), Access::ALL),
                (observer_key.public(), Access::READ_ONLY),
            ]),
            None,
        )
        .await
        .unwrap();
        let first = Client::connect(Network::direct(first_key), server.addr())
            .await
            .unwrap();
        let second = Client::connect(Network::direct(second_key.clone()), server.addr())
            .await
            .unwrap();
        let observer = Client::connect(Network::direct(observer_key), server.addr())
            .await
            .unwrap();
        let Response::Sessions(sessions) = first.call(Request::List).await.unwrap() else {
            panic!("sessions")
        };
        let session = sessions[0];
        for client in [&first, &second, &observer] {
            client.call(Request::Attach { session }).await.unwrap();
        }
        first.call(Request::Claim).await.unwrap();
        let initial = first.collaboration().await.unwrap();
        let other = second.collaboration().await.unwrap();
        assert_eq!(initial.participants.len(), 3);
        assert_ne!(initial.you, other.you);
        assert_eq!(initial.writer, Some(initial.you));
        assert!(
            observer
                .collaborate(CollaborationCommand::RequestControl)
                .await
                .is_err()
        );
        assert!(observer.call(Request::Claim).await.is_err());
        assert!(
            observer
                .call(Request::Resize {
                    columns: 90,
                    rows: 24
                })
                .await
                .is_err()
        );
        let observer_id = observer.collaboration().await.unwrap().you;
        assert!(
            first
                .collaborate(CollaborationCommand::Handoff {
                    participant: observer_id
                })
                .await
                .is_err()
        );
        let (change, requested) = tokio::join!(
            first.watch_collaboration(Some(initial.cursor)),
            second.collaborate(CollaborationCommand::RequestControl),
        );
        assert!(
            change
                .unwrap()
                .events
                .iter()
                .any(|e| matches!(e.kind, EventKind::ControlRequested(_)))
        );
        let request = requested.unwrap().requests[0].id;
        assert!(
            second
                .collaborate(CollaborationCommand::DecideControl {
                    request,
                    approve: true
                })
                .await
                .is_err()
        );
        let approved = first
            .collaborate(CollaborationCommand::DecideControl {
                request,
                approve: true,
            })
            .await
            .unwrap();
        assert_eq!(approved.writer, Some(other.you));
        assert!(
            first
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"old\n".to_vec()
                })
                .await
                .is_err()
        );
        assert!(matches!(
            second
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"new\n".to_vec()
                })
                .await
                .unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));
        let overlay = observer
            .collaborate(CollaborationCommand::Cursor {
                point: Some(Point { row: 0, column: 0 }),
            })
            .await
            .unwrap();
        assert_eq!(overlay.writer, Some(other.you));
        let before = second.collaboration().await.unwrap();
        let watch = second.watch_collaboration(Some(before.cursor));
        tokio::pin!(watch);
        tokio::select! { biased;
            result = &mut watch => panic!("idle room completed: {result:?}"),
            result = observer.call(Request::List) => { result.unwrap(); }
        }
        server.set_access(second_key.public(), None);
        assert!(watch.await.is_err());
        // Await the room departure event, not transport-close timing.
        second.close().await;
        let departed = observer
            .watch_collaboration(Some(overlay.cursor))
            .await
            .unwrap();
        assert!(!departed.participants.iter().any(|p| p.id == other.you));
        first.call(Request::Claim).await.unwrap();
        first.close().await;
        observer.close().await;
        server.shutdown().await;
    })
    .await
    .expect("collaboration transport deadline");
}
