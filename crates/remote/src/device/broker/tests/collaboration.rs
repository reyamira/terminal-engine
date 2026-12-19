use super::*;
use crate::collaboration::Command as CollaborationCommand;
#[tokio::test]
async fn app_presence_and_control_remain_isolated_across_handoff_and_revocation() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let f = Fixture::new().await;
        let session = f.sessions[0];
        f.call(f.app, session, Request::Claim).await.unwrap();
        let Response::Collaboration(other) = f
            .call(f.other, session, Request::Collaboration)
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        let Response::Collaboration(first) = f
            .call(f.app, session, Request::Collaboration)
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        assert_ne!(first.you, other.you);
        let Response::Collaboration(requested) = f
            .call(
                f.other,
                session,
                Request::Collaborate(CollaborationCommand::RequestControl),
            )
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        f.call(
            f.app,
            session,
            Request::Collaborate(CollaborationCommand::DecideControl {
                request: requested.requests[0].id,
                approve: true,
            }),
        )
        .await
        .unwrap();
        assert!(matches!(
            f.call(
                f.app,
                session,
                Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"wrong\n".to_vec()
                }
            )
            .await,
            Err(Error::Denied)
        ));
        assert!(matches!(
            f.call(
                f.other,
                session,
                Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"right\n".to_vec()
                }
            )
            .await
            .unwrap(),
            Response::Input(InputStatus::Accepted { .. })
        ));
        let observer_grant = grant(Access::READ_ONLY, None);
        assert!(matches!(
            f.broker
                .call(
                    f.other,
                    &observer_grant,
                    &f.host,
                    Some(session),
                    Request::Collaborate(CollaborationCommand::RequestControl)
                )
                .await,
            Err(Error::Denied)
        ));
        f.broker.revoke(f.other).await;
        let mut snapshot = match f
            .call(f.app, session, Request::Collaboration)
            .await
            .unwrap()
        {
            Response::Collaboration(snapshot) => snapshot,
            _ => panic!("snapshot"),
        };
        while snapshot.participants.iter().any(|p| p.id == other.you) {
            snapshot = match f
                .call(
                    f.app,
                    session,
                    Request::CollaborationWatch {
                        since: Some(snapshot.cursor),
                    },
                )
                .await
                .unwrap()
            {
                Response::Collaboration(snapshot) => snapshot,
                _ => panic!("snapshot"),
            };
        }
        assert_eq!(snapshot.writer, None);
        f.call(f.app, session, Request::Claim).await.unwrap();
        f.finish().await;
    })
    .await
    .expect("app collaboration deadline");
}

#[tokio::test]
async fn app_control_limits_constrain_handoff_and_expire_host_authority() {
    tokio::time::timeout(Duration::from_secs(6), async {
        let f = Fixture::new().await;
        let session = f.sessions[0];
        f.call(f.app, session, Request::Claim).await.unwrap();
        let observer = SecretKey::generate().public();
        let read_only = grant(Access::READ_ONLY, None);
        let Response::Collaboration(observer_snapshot) = f
            .broker
            .call(
                observer,
                &read_only,
                &f.host,
                Some(session),
                Request::Collaboration,
            )
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        assert!(
            !observer_snapshot
                .participants
                .iter()
                .find(|p| p.id == observer_snapshot.you)
                .unwrap()
                .can_control
        );
        assert!(
            f.call(
                f.app,
                session,
                Request::Collaborate(CollaborationCommand::Handoff {
                    participant: observer_snapshot.you,
                })
            )
            .await
            .is_err()
        );
        f.call(
            f.app,
            session,
            Request::Resize {
                columns: 90,
                rows: 24,
            },
        )
        .await
        .unwrap();
        // Closing an observer must neither require write permission nor release another app.
        f.broker
            .call(
                observer,
                &read_only,
                &f.host,
                Some(session),
                Request::Release,
            )
            .await
            .unwrap();
        f.call(
            f.app,
            session,
            Request::Resize {
                columns: 91,
                rows: 24,
            },
        )
        .await
        .unwrap();
        let observer_client = f.broker.state.lock().unwrap().slots
            [&(f.host.addr.id, Some(session), observer)]
            .client
            .get()
            .unwrap()
            .clone();
        observer_client.reconnect().await.unwrap();
        let Response::Collaboration(reconnected) = f
            .broker
            .call(
                observer,
                &read_only,
                &f.host,
                Some(session),
                Request::Collaboration,
            )
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        assert_ne!(reconnected.you, observer_snapshot.you);
        assert!(
            !reconnected
                .participants
                .iter()
                .find(|p| p.id == reconnected.you)
                .unwrap()
                .can_control
        );
        assert!(
            f.call(
                f.app,
                session,
                Request::Collaborate(CollaborationCommand::Handoff {
                    participant: reconnected.you,
                })
            )
            .await
            .is_err()
        );

        let expiry = now() + 2;
        let expiring = Grant {
            expires: Some(expiry),
            ..grant(Access::ALL, None)
        };
        let Response::Collaboration(recipient) = f
            .broker
            .call(
                f.other,
                &expiring,
                &f.host,
                Some(session),
                Request::Collaboration,
            )
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        let waiting = SecretKey::generate().public();
        let Response::Collaboration(waiting_snapshot) = f
            .broker
            .call(
                waiting,
                &expiring,
                &f.host,
                Some(session),
                Request::Collaboration,
            )
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        f.call(
            f.app,
            session,
            Request::Collaborate(CollaborationCommand::Handoff {
                participant: recipient.you,
            }),
        )
        .await
        .unwrap();
        crate::server::wait_expiry(Some(expiry)).await;
        // Expiry releases a handed-off lease even without a recipient call.
        f.call(f.app, session, Request::Claim).await.unwrap();
        assert!(
            f.call(
                f.app,
                session,
                Request::Collaborate(CollaborationCommand::Handoff {
                    participant: waiting_snapshot.you,
                })
            )
            .await
            .is_err()
        );
        let Response::Collaboration(snapshot) = f
            .call(f.app, session, Request::Collaboration)
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        assert_eq!(snapshot.writer, Some(snapshot.you));
        assert!(
            snapshot
                .participants
                .iter()
                .filter(|p| [recipient.you, waiting_snapshot.you].contains(&p.id))
                .all(|p| !p.can_control)
        );
        f.broker.revoke(observer).await;
        f.call(
            f.app,
            session,
            Request::Resize {
                columns: 92,
                rows: 24,
            },
        )
        .await
        .unwrap();
        f.finish().await;
    })
    .await
    .expect("control limits deadline");
}

#[tokio::test]
async fn pool_pressure_preserves_a_handoff_before_recipient_claim_or_presence() {
    tokio::time::timeout(Duration::from_secs(6), async {
        let f = Fixture::with_sessions(HOST_SLOTS + 3).await;
        let session = f.sessions[0];
        // This app has never requested collaboration state or claimed the writer.
        f.call(f.other, session, Request::Attach { session })
            .await
            .unwrap();
        f.call(f.app, session, Request::Claim).await.unwrap();
        let Response::Collaboration(snapshot) = f
            .call(f.app, session, Request::Collaboration)
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        let recipient = snapshot
            .participants
            .iter()
            .find(|p| p.id != snapshot.you)
            .unwrap()
            .id;
        f.call(
            f.app,
            session,
            Request::Collaborate(CollaborationCommand::Handoff {
                participant: recipient,
            }),
        )
        .await
        .unwrap();
        for &other in &f.sessions[1..] {
            f.call(f.other, other, Request::Attach { session: other })
                .await
                .unwrap();
        }
        let Response::Collaboration(snapshot) = f
            .call(f.app, session, Request::Collaboration)
            .await
            .unwrap()
        else {
            panic!("snapshot")
        };
        assert_eq!(snapshot.writer, Some(recipient));
        assert!(matches!(
            f.call(f.app, session, Request::Claim).await,
            Err(Error::WriterOwned)
        ));
        f.call(f.other, session, Request::Release).await.unwrap();
        f.call(f.app, session, Request::Claim).await.unwrap();
        f.finish().await;
    })
    .await
    .expect("handoff eviction deadline");
}
