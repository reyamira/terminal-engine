use super::*;

#[tokio::test]
async fn admitted_semantic_watches_never_block_commands_or_revocation() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let f = Fixture::new().await;
        let session = f.sessions[0];
        f.call(f.app, session, Request::Claim).await.unwrap();
        let Response::SemanticUpdate(initial) = f
            .call(f.other, session, Request::SemanticWatch { since: None })
            .await
            .unwrap()
        else {
            panic!("expected semantic initial state")
        };
        let access = grant(
            Access {
                history: true,
                ..Access::READ_ONLY
            },
            None,
        );
        for revoke in [false, true] {
            {
                let watch = f.broker.call(
                    f.other,
                    &access,
                    &f.host,
                    Some(session),
                    Request::SemanticWatch {
                        since: Some(initial.cursor),
                    },
                );
                tokio::pin!(watch);
                // The slot is already initialized and idle. This poll admits the
                // request before the command, without relying on transport timing.
                pending_once(watch.as_mut()).await;
                assert!(matches!(
                    f.call(f.app, session, Request::Receipt { id: Uuid::new_v4() })
                        .await
                        .unwrap(),
                    Response::Input(InputStatus::Unknown)
                ));
                if revoke {
                    f.broker.revoke(f.other).await;
                    assert!(matches!(watch.await, Err(Error::Denied)));
                }
                // Otherwise dropping the pending watch cancels only its stream.
            }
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
        }
        f.call(f.app, session, Request::Release).await.unwrap();
        f.finish().await;
    })
    .await
    .expect("admitted semantic watch concurrency deadline");
}
