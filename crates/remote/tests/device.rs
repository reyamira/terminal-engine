#![cfg(feature = "device")]

use serde_json::Value;
use std::{path::Path, time::Duration};
use terminal_engine_remote::{
    Access, Error, Request, Response, SecretKey, SessionId, Uuid,
    device::{Config, Control, Device, DeviceClient, Grant, Identity, control, registry},
};

fn approval(name: &str, write: bool) -> Identity {
    Identity {
        name: name.into(),
        grant: Grant {
            access: Access {
                write,
                ..Access::READ_ONLY
            },
            session: None,
            expires: None,
        },
    }
}
async fn app(dir: &Path, node: &Device, name: &str, write: bool) -> DeviceClient {
    let key = SecretKey::generate();
    let client = DeviceClient::new(node.local_addr().clone(), key)
        .await
        .unwrap();
    assert!(matches!(
        client.call(Control::Hosts).await,
        Err(Error::Denied)
    ));
    control(
        dir,
        Control::SetApp {
            id: client.id(),
            identity: approval(name, write),
        },
    )
    .await
    .unwrap();
    client
}
async fn start(dir: &Path, config: Config) -> Device {
    registry::initialize(dir).unwrap();
    Device::start(dir, config).await.unwrap()
}
fn host_config() -> Config {
    Config {
        commands: vec![vec!["/bin/cat".into()], vec!["/bin/cat".into()]],
        history: true,
        ..Default::default()
    }
}

async fn share(h: &Path, d: &Path) -> Vec<SessionId> {
    let sessions: Vec<SessionId> =
        serde_json::from_value(control(h, Control::Sessions).await.unwrap()).unwrap();
    let token: Value = control(
        h,
        Control::Share {
            name: "guest".into(),
            session: sessions[0],
            write: false,
            ttl: 90,
        },
    )
    .await
    .unwrap();
    let answer = control(
        d,
        Control::Redeem {
            ticket: token.as_str().unwrap().into(),
            name: "shared".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(answer["approved"], true);
    sessions
}

#[tokio::test]
async fn separate_local_apps_share_a_device_but_not_authority() {
    tokio::time::timeout(Duration::from_secs(18), async {
        let base = tempfile::tempdir().unwrap();
        let h = base.path().join("host");
        let d = base.path().join("client");
        let host = start(&h, host_config()).await;
        let device = start(&d, Config::default()).await;
        let peer = device.id();
        let token = control(
            &h,
            Control::Invite {
                name: "laptop".into(),
                grant: approval("", true).grant,
                ttl: 300,
                automatic: false,
            },
        )
        .await
        .unwrap();
        let enroll = Control::Redeem {
            ticket: token.as_str().unwrap().into(),
            name: "workstation".into(),
        };
        assert_eq!(
            control(&d, enroll.clone()).await.unwrap()["approved"],
            false
        );
        assert!(control(&d, enroll).await.is_err());
        assert_eq!(
            control(&h, Control::Status).await.unwrap()["pending"][peer.to_string()]["name"],
            "laptop"
        );
        control(&h, Control::Approve { id: peer }).await.unwrap();
        let a = app(&d, &device, "writer", true).await;
        let b = app(&d, &device, "observer", false).await;
        assert!(matches!(a.call(Control::Status).await, Err(Error::Denied)));
        let remote = |session, request| Control::Remote {
            host: host.id(),
            session,
            request,
        };
        let sessions = a.call(remote(None, Request::List)).await.unwrap();
        let session: SessionId = serde_json::from_value(sessions["sessions"][0].clone()).unwrap();
        let cmd = |req| remote(Some(session), req);
        a.call(cmd(Request::Claim)).await.unwrap();
        assert!(b.call(cmd(Request::Claim)).await.is_err());
        let id = Uuid::new_v4();
        let sent = a
            .call(cmd(Request::Input {
                id,
                bytes: b"hello\n".to_vec(),
            }))
            .await
            .unwrap();
        assert!(matches!(
            serde_json::from_value::<Response>(sent).unwrap(),
            Response::Input(_)
        ));
        let sync = b.call(cmd(Request::Sync { since: None })).await.unwrap();
        assert!(matches!(
            serde_json::from_value::<Response>(sync).unwrap(),
            Response::Update(_)
        ));
        let active = control(&h, Control::Status).await.unwrap();
        assert_eq!(
            active["active"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|c| c["session"] == serde_json::json!(session))
                .count(),
            1
        );
        control(&d, Control::RevokeApp { id: a.id() })
            .await
            .unwrap();
        assert!(a.call(remote(None, Request::List)).await.is_err());
        assert_eq!(b.call(remote(None, Request::List)).await.unwrap(), sessions);
        control(&h, Control::RevokeDevice { id: peer })
            .await
            .unwrap();
        assert!(b.call(remote(None, Request::List)).await.is_err());
        a.close().await;
        b.close().await;
        device.shutdown().await.unwrap();
        let restored = Device::start(&d, Config::default()).await.unwrap();
        assert_eq!(peer, restored.id());
        let state = control(&d, Control::Status).await.unwrap();
        assert!(state["apps"].get(a.id().to_string()).is_none());
        assert_eq!(state["hosts"][host.id().to_string()]["name"], "workstation");
        restored.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
    })
    .await
    .expect("local enrollment and revocation deadline");
}

#[tokio::test]
async fn one_session_invitation_does_not_authorize_another_session_or_export() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let base = tempfile::tempdir().unwrap();
        let h = base.path().join("host");
        let d = base.path().join("guest");
        let host = start(&h, host_config()).await;
        let guest = start(&d, Config::default()).await;
        let sessions = share(&h, &d).await;
        let call = |session, request| {
            control(
                &d,
                Control::Remote {
                    host: host.id(),
                    session,
                    request,
                },
            )
        };
        assert_eq!(
            call(None, Request::List).await.unwrap()["sessions"],
            serde_json::json!([sessions[0]])
        );
        call(Some(sessions[0]), Request::Sync { since: None })
            .await
            .unwrap();
        assert!(
            call(Some(sessions[1]), Request::Sync { since: None })
                .await
                .is_err()
        );
        assert!(call(Some(sessions[0]), Request::Checkpoint).await.is_err());
        assert!(call(Some(sessions[0]), Request::Claim).await.is_err());
        guest.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
    })
    .await
    .expect("local share deadline");
}

#[tokio::test]
async fn owner_can_revoke_an_app_while_its_watches_fill_local_capacity() {
    use futures_util::{StreamExt, stream::FuturesUnordered};

    tokio::time::timeout(Duration::from_secs(12), async {
        let root = tempfile::tempdir().unwrap();
        let h = root.path().join("host");
        let d = root.path().join("guest");
        let host = start(&h, host_config()).await;
        let guest = start(&d, Config::default()).await;
        let session = share(&h, &d).await[0];
        let viewer = app(&d, &guest, "watcher", false).await;
        let remote = |request| Control::Remote {
            host: host.id(),
            session: Some(session),
            request,
        };
        let initial = viewer
            .call(remote(Request::Sync { since: None }))
            .await
            .unwrap();
        let Response::Update(update) = serde_json::from_value(initial).unwrap() else {
            panic!("expected initial update")
        };
        let mut watches = (0..65)
            .map(|_| {
                viewer.call(remote(Request::Watch {
                    since: update.cursor,
                }))
            })
            .collect::<FuturesUnordered<_>>();
        // The first refusal is the barrier. The remaining calls stay pending
        // until the owner revokes this identity, without generating PTY output.
        assert!(watches.next().await.unwrap().is_err());
        let id = viewer.id();
        assert_eq!(
            control(&d, Control::Status).await.unwrap()["apps"][id.to_string()]["name"],
            "watcher"
        );
        control(&d, Control::RevokeApp { id }).await.unwrap();
        while let Some(result) = watches.next().await {
            assert!(matches!(result, Err(Error::Denied)), "{result:?}");
        }
        viewer.close().await;
        guest.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
    })
    .await
    .expect("owner must not queue behind application watches");
}
