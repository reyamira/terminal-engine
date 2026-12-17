use super::*;
use crate::{Access, Client, Host, Launch, Request, Response, Server};
use std::{collections::HashMap, process::Command};
use terminal_engine::SemanticEvent;
use tokio::time::timeout;

#[tokio::test]
async fn semantic_subscription_delivers_events_cancels_independently_and_revokes_history() {
    timeout(Duration::from_secs(5), async {
        let key = SecretKey::generate();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            Host::with_semantic_history(
                vec![Launch {
                    command: Command::new("/bin/cat"),
                    options: Default::default(),
                    history: None,
                }],
                64,
            )
            .unwrap(),
            HashMap::from([(key.public(), Access::ALL)]),
            None,
        )
        .await
        .unwrap();
        let client = Client::connect(Network::direct(key.clone()), server.addr())
            .await
            .unwrap();
        let Response::Sessions(sessions) = client.call(Request::List).await.unwrap() else {
            panic!("sessions")
        };
        let session = sessions[0];
        client.call(Request::Attach { session }).await.unwrap();
        client.call(Request::Claim).await.unwrap();
        let mut subscription = client.subscribe_semantic(None).await.unwrap();
        let initial = subscription.next().await.unwrap();
        assert_eq!(initial.cursor.session, session);
        assert!(initial.snapshot.is_some());
        // This input must finish while the semantic request uses its own stream.
        let (first, input) = tokio::join!(
            subscription.next(),
            client.call(Request::Input {
                id: crate::Uuid::new_v4(),
                bytes: b"\x1b]2;semantic-network-marker\x07\n".to_vec(),
            })
        );
        input.unwrap();
        let mut page = first.unwrap();
        loop {
            assert_eq!(page.cursor.session, session);
            if page.timeline.entries.iter().any(|entry| {
                matches!(
                    &entry.event,
                    SemanticEvent::Title(Some(title)) if title.text == "semantic-network-marker"
                )
            }) {
                break;
            }
            page = subscription.next().await.unwrap();
        }
        let cursor = subscription.cursor();
        {
            let pending = subscription.next();
            tokio::pin!(pending);
            tokio::select! {
                biased;
                result = &mut pending => panic!("idle semantic read completed: {result:?}"),
                result = client.call(Request::List) => { result.unwrap(); }
            }
        }
        assert_eq!(subscription.cursor(), cursor);
        assert!(matches!(
            client
                .call(Request::Resize {
                    columns: 81,
                    rows: 25
                })
                .await
                .unwrap(),
            Response::Ok
        ));
        // Resizing can report a mode sample, so take a fresh current-state position.
        let mut subscription = client.subscribe_semantic(None).await.unwrap();
        subscription.next().await.unwrap();
        let cursor = subscription.cursor();
        {
            let pending = subscription.next();
            tokio::pin!(pending);
            tokio::select! {
                biased;
                result = &mut pending => panic!("idle semantic read completed: {result:?}"),
                result = client.call(Request::List) => { result.unwrap(); }
            }
            server.set_access(key.public(), Some(Access::READ_ONLY));
            assert!(pending.await.is_err());
        }
        assert_eq!(subscription.cursor(), cursor);
        assert!(
            client
                .call(Request::SemanticWatch { since: None })
                .await
                .is_err()
        );
        client.close().await;
        server.shutdown().await;
    })
    .await
    .expect("semantic local transport deadline");
}
