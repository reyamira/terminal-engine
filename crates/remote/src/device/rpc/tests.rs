use super::*;

#[tokio::test]
async fn local_subscriptions_outlive_reply_deadlines_and_cancel_their_connections() {
    timeout(Duration::from_secs(3), async {
        let server = loopback(SecretKey::generate()).await.unwrap();
        let client = DeviceClient::new(server.addr(), SecretKey::generate())
            .await
            .unwrap();
        let session: SessionId = serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        let cursor = crate::Cursor { session, sequence: 0 };
        for request in [
            Request::Watch { since: cursor },
            Request::ViewWatch { since: cursor },
            Request::SemanticWatch { since: None },
            Request::Semantic,
        ] {
            let subscription = request.is_subscription();
            let deadline = Duration::from_millis(20);
            let mut call = Box::pin(client.request_with_deadline::<Value>(
                Control::Remote { host: server.id(), session: Some(session), request },
                deadline,
            ));
            let accept = async {
                let conn = server.accept().await.unwrap().await.unwrap();
                let message = read_request::<LocalProtocol>(&conn).await.unwrap().unwrap();
                assert!(matches!(message, LocalMessage::Terminal(_)));
                (conn, message)
            };
            let (conn, message) = tokio::select! {
                result = &mut call => panic!("request ended before admission: {result:?}"),
                accepted = accept => accepted,
            };
            if subscription {
                // This timer tests the reply deadline, not subscription discovery.
                tokio::select! {
                    result = &mut call => panic!("idle subscription had a reply deadline: {result:?}"),
                    _ = tokio::time::sleep(deadline * 2) => {},
                }
                drop(call);
            } else {
                assert!(matches!(call.await, Err(Error::Uncertain(_))));
            }
            // A dropped or timed-out call must wake the real RPC server.
            conn.closed().await;
            drop(message);
        }
        client.close().await;
        server.close().await;
    }).await.expect("local RPC cancellation deadline");
}
