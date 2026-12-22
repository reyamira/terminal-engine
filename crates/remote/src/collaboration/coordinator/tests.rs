use super::*;
use crate::{
    Access, Host, Launch, Network, SecretKey, Server,
    target::{LeaseState, Target},
};
use std::{collections::HashMap, process::Command as ProcessCommand, sync::Arc, time::Duration};

fn launch() -> Launch {
    Launch {
        command: ProcessCommand::new("/bin/cat"),
        options: Default::default(),
        history: None,
    }
}

async fn remote(server: &Server, key: &SecretKey, session: crate::SessionId) -> TargetClient {
    Target::remote(Network::direct(key.clone()), server.addr())
        .await
        .unwrap()
        .attach(session)
        .await
        .unwrap()
}

#[tokio::test]
async fn real_peers_keep_rooms_identities_events_and_control_separate() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let owner = SecretKey::generate();
        let peer = SecretKey::generate();
        let observer = SecretKey::generate();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            Host::new(vec![launch(), launch()]).unwrap(),
            HashMap::from([
                (owner.public(), Access::ALL),
                (peer.public(), Access::ALL),
                (observer.public(), Access::READ_ONLY),
            ]),
            None,
        )
        .await
        .unwrap();
        let source = Target::remote(Network::direct(owner.clone()), server.addr())
            .await
            .unwrap();
        let sessions = source.sessions().await.unwrap();
        let references = sessions
            .iter()
            .map(|session| SessionRef {
                owner: server.addr().id,
                session: *session,
            })
            .collect::<Vec<_>>();
        let mut first = source.attach(sessions[0]).await.unwrap();
        first.claim().await.unwrap();
        let second = remote(&server, &owner, sessions[1]).await;
        let mut peer_first = remote(&server, &peer, sessions[0]).await;
        let mut peer_second = remote(&server, &peer, sessions[1]).await;
        let mut viewer = remote(&server, &observer, sessions[0]).await;
        let mut coordinator = Coordinator::new(2).unwrap();
        coordinator.insert(references[0], first).unwrap();
        coordinator.insert(references[1], second).unwrap();
        let mut replacement = coordinator.remove(references[1]).unwrap();
        std::mem::swap(
            coordinator.client_mut(references[0]).unwrap(),
            &mut replacement,
        );
        let before = peer_second.collaboration().await.unwrap().cursor;
        assert!(
            coordinator
                .command(references[0], Command::RequestControl)
                .await
                .is_err()
        );
        assert_eq!(peer_second.collaboration().await.unwrap().cursor, before);
        std::mem::swap(
            coordinator.client_mut(references[0]).unwrap(),
            &mut replacement,
        );
        coordinator.insert(references[1], replacement).unwrap();
        let initial = coordinator.refresh(references[0]).await.unwrap().clone();
        let other = coordinator.refresh(references[1]).await.unwrap().clone();
        assert_ne!(initial.you, other.you);
        assert_eq!(
            initial
                .participants
                .iter()
                .find(|p| p.id == initial.you)
                .unwrap()
                .peer,
            owner.public()
        );
        assert_eq!(
            other
                .participants
                .iter()
                .find(|p| p.id == other.you)
                .unwrap()
                .peer,
            owner.public()
        );
        let peer_presence = peer_first.collaboration().await.unwrap();
        let wrong_room = peer_second.collaboration().await.unwrap().you;
        let viewer_id = viewer.collaboration().await.unwrap().you;
        assert!(viewer.collaborate(Command::RequestControl).await.is_err());
        assert!(
            coordinator
                .command(
                    references[0],
                    Command::Handoff {
                        participant: wrong_room
                    }
                )
                .await
                .is_err()
        );
        coordinator
            .client_mut(references[0])
            .unwrap()
            .claim()
            .await
            .unwrap();
        assert!(
            coordinator
                .command(
                    references[0],
                    Command::Handoff {
                        participant: viewer_id
                    }
                )
                .await
                .is_err()
        );
        coordinator
            .client_mut(references[0])
            .unwrap()
            .claim()
            .await
            .unwrap();
        coordinator.refresh(references[0]).await.unwrap();

        peer_first
            .collaborate(Command::Notify {
                participant: Some(initial.you),
                text: "only this attachment".into(),
            })
            .await
            .unwrap();
        // A command response must not consume queued notification events.
        coordinator
            .command(
                references[0],
                Command::Presence {
                    name: "same label".into(),
                },
            )
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let (changed, snapshot) = coordinator.watch(&cancel).await.unwrap();
        assert_eq!(changed, references[0]);
        let snapshot = snapshot.unwrap();
        assert!(snapshot.events.iter().any(|event| matches!(&event.kind,
            super::super::EventKind::Notification { text, .. } if text == "only this attachment")));
        // Independent wire watches can complete in either order. Publish the
        // second room's change only after the first room's event is delivered.
        peer_second
            .collaborate(Command::Presence {
                name: "same label".into(),
            })
            .await
            .unwrap();
        let (changed, snapshot) = coordinator.watch(&cancel).await.unwrap();
        assert_eq!(changed, references[1]);
        assert!(
            snapshot
                .unwrap()
                .events
                .iter()
                .all(|event| !matches!(event.kind, super::super::EventKind::Notification { .. }))
        );
        assert!(
            viewer
                .watch_collaboration(Some(peer_presence.cursor))
                .await
                .unwrap()
                .events
                .iter()
                .all(|event| !matches!(event.kind, super::super::EventKind::Notification { .. }))
        );

        let requested = peer_first
            .collaborate(Command::RequestControl)
            .await
            .unwrap();
        let request = requested
            .requests
            .iter()
            .find(|r| r.participant == peer_presence.you)
            .unwrap()
            .id;
        let approved = coordinator
            .command(
                references[0],
                Command::DecideControl {
                    request,
                    approve: true,
                },
            )
            .await
            .unwrap();
        assert_eq!(approved.writer, Some(peer_presence.you));
        assert!(
            coordinator
                .client_mut(references[0])
                .unwrap()
                .send("denied")
                .await
                .is_err()
        );
        peer_first.claim().await.unwrap();
        assert!(matches!(
            peer_first.send("accepted\n").await.unwrap().1,
            crate::InputStatus::Accepted { .. }
        ));
        assert_eq!(peer_second.collaboration().await.unwrap().writer, None);
        coordinator.refresh(references[0]).await.unwrap();
        coordinator
            .client_mut(references[1])
            .unwrap()
            .close()
            .await
            .unwrap();
        let mut isolated_failure = false;
        for _ in 0..2 {
            let (reference, result) = coordinator.watch(&cancel).await.unwrap();
            if reference == references[1] {
                assert!(result.is_err());
                isolated_failure = true;
                break;
            }
            result.unwrap();
        }
        assert!(isolated_failure);
        assert!(coordinator.get(references[0]).unwrap().snapshot().is_some());
        assert!(coordinator.get(references[1]).unwrap().snapshot().is_none());
        for (_, result) in coordinator.close().await {
            result.unwrap();
        }
        peer_first.close().await.unwrap();
        peer_second.close().await.unwrap();
        viewer.close().await.unwrap();
        server.shutdown().await;
    })
    .await
    .expect("coordinator real-peer deadline");
}

#[tokio::test]
async fn reconnect_resets_presence_and_cancellation_preserves_host_control() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let key = SecretKey::generate();
        let contender_key = SecretKey::generate();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            Host::new(vec![launch()]).unwrap(),
            HashMap::from([
                (key.public(), Access::ALL),
                (contender_key.public(), Access::ALL),
            ]),
            None,
        )
        .await
        .unwrap();
        let source = Target::remote(Network::direct(key.clone()), server.addr())
            .await
            .unwrap();
        let session = source.sessions().await.unwrap()[0];
        let reference = SessionRef {
            owner: server.addr().id,
            session,
        };
        let mut client = source.attach(session).await.unwrap();
        client.claim().await.unwrap();
        let mut contender = remote(&server, &contender_key, session).await;
        let mut coordinator = Coordinator::new(1).unwrap();
        coordinator.insert(reference, client).unwrap();
        let before = coordinator.refresh(reference).await.unwrap().clone();
        // Exercise the real wire's text-encoded stale-incarnation refusal.
        coordinator.rooms[0].delivered.as_mut().unwrap().incarnation = crate::Uuid::new_v4();
        let (_, reset) = coordinator.watch(&CancellationToken::new()).await.unwrap();
        let reset = reset.unwrap();
        assert!(reset.gap);
        assert_eq!(reset.writer, Some(before.you));
        let rejected = coordinator
            .insert(reference, remote(&server, &key, session).await)
            .unwrap_err();
        let mut rejected_client = rejected.client;
        let rejected_id = rejected_client.collaboration().await.unwrap().you;
        let mut active = server.subscribe_active();
        rejected_client.close().await.unwrap();
        // Closing the client does not await the host's attachment cleanup.
        // No other connection changes here; removal publishes after host cleanup.
        active.changed().await.unwrap();
        assert!(
            server
                .active()
                .iter()
                .all(|client| client.id != rejected_id)
        );
        // Consume the rejected attachment's join/leave events before waiting idle.
        let cancel = CancellationToken::new();
        let (_, snapshot) = coordinator.watch(&cancel).await.unwrap();
        assert!(
            snapshot
                .unwrap()
                .participants
                .iter()
                .all(|participant| participant.id != rejected_id)
        );
        {
            let waiting = coordinator.watch(&cancel);
            tokio::pin!(waiting);
            assert!(futures_util::poll!(waiting.as_mut()).is_pending());
            cancel.cancel();
            assert!(waiting.await.is_none());
        }
        assert!(contender.claim().await.is_err());
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(coordinator.watch(&cancelled).await.is_none());
        coordinator
            .command(
                reference,
                Command::Presence {
                    name: "old connection".into(),
                },
            )
            .await
            .unwrap();
        coordinator
            .client_mut(reference)
            .unwrap()
            .reconnect()
            .await
            .unwrap();
        let after = coordinator.refresh(reference).await.unwrap();
        assert_ne!(after.you, before.you);
        assert!(after.gap);
        assert!(after.events.is_empty());
        assert_eq!(after.writer, None);
        assert!(
            after
                .participants
                .iter()
                .find(|p| p.id == after.you)
                .unwrap()
                .name
                .is_empty()
        );
        assert_eq!(
            coordinator.client_mut(reference).unwrap().lease(),
            LeaseState::Unclaimed
        );
        contender.claim().await.unwrap();
        contender.close().await.unwrap();
        coordinator.close().await.pop().unwrap().1.unwrap();
        server.shutdown().await;
    })
    .await
    .expect("coordinator reconnect deadline");
}

#[tokio::test]
async fn local_watch_cancellation_and_stale_snapshots_preserve_authority() {
    tokio::time::timeout(Duration::from_secs(3), async {
        assert!(Coordinator::new(0).is_err());
        assert!(Coordinator::new(MAX_ROOMS + 1).is_err());
        let host = Arc::new(Host::new(vec![launch(), launch()]).unwrap());
        let target = Target::local(host.clone(), Access::ALL);
        let sessions = target.sessions().await.unwrap();
        let session = sessions[0];
        let reference = SessionRef {
            owner: SecretKey::generate().public(),
            session,
        };
        let mut client = target.attach(session).await.unwrap();
        client.claim().await.unwrap();
        let mut observer = Target::local(host.clone(), Access::READ_ONLY)
            .attach(session)
            .await
            .unwrap();
        let mut coordinator = Coordinator::new(1).unwrap();
        coordinator.insert(reference, client).unwrap();
        let other_reference = SessionRef {
            session: sessions[1],
            ..reference
        };
        let mut other = Target::local(host.clone(), Access::ALL)
            .attach(other_reference.session)
            .await
            .unwrap();
        other.claim().await.unwrap();
        let rejected = coordinator.insert(other_reference, other).unwrap_err();
        assert!(matches!(rejected.error, Error::Busy));
        let mut retained = rejected.client;
        assert_eq!(retained.lease(), LeaseState::Held);
        retained.close().await.unwrap();
        let initial = coordinator.refresh(reference).await.unwrap().clone();
        let cancel = CancellationToken::new();
        for _ in 0..8 {
            let wait = coordinator.watch(&cancel);
            tokio::pin!(wait);
            assert!(futures_util::poll!(wait.as_mut()).is_pending());
            // This owner turn follows any queued watch request, with no sleep.
            observer.collaboration().await.unwrap();
            drop(wait);
        }
        let client = coordinator.client_mut(reference).unwrap();
        assert_eq!(client.lease(), LeaseState::Held);
        assert!(matches!(
            client.send("still held\n").await.unwrap().1,
            crate::InputStatus::Accepted { .. }
        ));
        let newer = coordinator
            .command(
                reference,
                Command::Presence {
                    name: "current".into(),
                },
            )
            .await
            .unwrap()
            .clone();
        let room = &mut coordinator.rooms[0];
        room.accept(initial, true).unwrap();
        assert_eq!(room.snapshot().unwrap().cursor, newer.cursor);
        assert_eq!(
            room.snapshot()
                .unwrap()
                .participants
                .iter()
                .find(|p| p.id == newer.you)
                .unwrap()
                .name,
            "current"
        );
        let mut wrong = newer;
        wrong.cursor.session =
            serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        assert!(room.accept(wrong, true).is_err());
        coordinator.rooms[0].delivered.as_mut().unwrap().incarnation = crate::Uuid::new_v4();
        let (_, reset) = coordinator.watch(&cancel).await.unwrap();
        let reset = reset.unwrap();
        assert!(reset.gap);
        assert!(reset.events.is_empty());
        coordinator.close().await.pop().unwrap().1.unwrap();
        observer.close().await.unwrap();
    })
    .await
    .expect("local collaboration cancellation deadline");
}
