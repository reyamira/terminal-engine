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
