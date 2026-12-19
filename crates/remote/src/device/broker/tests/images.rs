use super::*;
use crate::{
    Replica, SyncOutcome,
    device::{Config, Control, Device, DeviceClient, Identity, registry},
};
use base64::Engine;
use std::{io::Write, path::Path, sync::Arc};
use terminal_engine::{ImagePolicy, SessionOptions};

async fn device(dir: &Path) -> (Device, DeviceClient) {
    registry::initialize(dir).unwrap();
    let node = Device::start(dir, Config::default()).await.unwrap();
    let owner = DeviceClient::new(
        node.local_addr().clone(),
        crate::read_key(&dir.join("owner.key")).unwrap(),
    )
    .await
    .unwrap();
    (node, owner)
}

fn identity(session: Option<SessionId>) -> Identity {
    Identity {
        name: "image flow".into(),
        grant: grant(Access::ALL, session),
    }
}

fn image_object() -> (tempfile::NamedTempFile, String) {
    let mut object = tempfile::Builder::new()
        .prefix("terminal-engine-device-")
        .tempfile_in("/dev/shm")
        .unwrap();
    object.write_all(&[23, 89, 144, 255]).unwrap();
    let name = format!("/{}", object.path().file_name().unwrap().to_str().unwrap());
    let payload = base64::engine::general_purpose::STANDARD.encode(name.as_bytes());
    (object, payload)
}

#[tokio::test]
async fn shared_memory_images_cross_published_provider_and_device_broker() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let root = tempfile::tempdir().unwrap();
        let (source, source_owner) = device(&root.path().join("source")).await;
        let (broker, broker_owner) = device(&root.path().join("broker")).await;
        let publisher = DeviceClient::new(source.local_addr().clone(), SecretKey::generate())
            .await
            .unwrap();
        let app = DeviceClient::new(broker.local_addr().clone(), SecretKey::generate())
            .await
            .unwrap();
        let (first, first_payload) = image_object();
        let (second, second_payload) = image_object();
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(format!(
            "read first; printf '\\033_Ga=T,t=s,f=32,s=1,v=1,i=71,q=2;{first_payload}\\033\\\\'; \
             read second; printf '\\033_Ga=T,t=s,f=32,s=1,v=1,i=72,q=2;{second_payload}\\033\\\\'; \
             read delete; printf '\\033_Ga=d,d=I,i=71,q=2\\033\\\\'; \
             printf '\\033_Ga=d,d=I,i=72,q=2\\033\\\\'; \
             read done"
        ));
        let host = Arc::new(
            Host::new(vec![Launch {
                command,
                options: SessionOptions::default()
                    .with_image_policy(ImagePolicy::default().with_shared_memory_access(true)),
                history: None,
            }])
            .unwrap(),
        );
        let session = publisher.publishable_sessions(&host).await.unwrap()[0];
        source_owner
            .call(Control::SetPublisher {
                id: publisher.id(),
                identity: identity(Some(session)),
            })
            .await
            .unwrap();
        let publication = publisher.publish(host, vec![session]).await.unwrap();
        source_owner
            .call(Control::SetDevice {
                id: broker.id(),
                identity: identity(Some(session)),
            })
            .await
            .unwrap();
        let status = source_owner.call(Control::Status).await.unwrap();
        broker_owner
            .call(Control::Remember {
                id: source.id(),
                contact: Contact {
                    name: "image source".into(),
                    addr: serde_json::from_value(status["address"].clone()).unwrap(),
                },
            })
            .await
            .unwrap();
        broker_owner
            .call(Control::SetApp {
                id: app.id(),
                identity: identity(Some(session)),
            })
            .await
            .unwrap();
        assert_eq!(app.sessions(source.id()).await.unwrap(), [session]);
        app.claim(source.id(), session).await.unwrap();
        let mut replica = Replica::new();
        assert_eq!(
            app.sync(source.id(), session, &mut replica).await.unwrap(),
            SyncOutcome::Full,
        );
        let local_session = replica.session().unwrap().id();

        // The next image must arrive correctly when the app already has a
        // resource cached from an earlier image substream.
        for (id, input, object) in [
            (71, b"first\n".as_slice(), &first),
            (72, b"second\n".as_slice(), &second),
        ] {
            assert!(matches!(
                app.input(source.id(), session, Uuid::new_v4(), input.to_vec())
                    .await
                    .unwrap(),
                InputStatus::Accepted { .. }
            ));
            loop {
                app.watch(source.id(), session, &mut replica).await.unwrap();
                if replica
                    .session()
                    .unwrap()
                    .with_image(id, |image| {
                        assert_eq!(image.pixels, &[23, 89, 144, 255]);
                    })
                    .is_ok()
                {
                    break;
                }
                assert!(
                    !replica.is_complete(),
                    "source exited before publishing the image"
                );
            }
            assert!(
                !object.path().exists(),
                "only the source may acquire and unlink shared memory"
            );
            assert_eq!(replica.session().unwrap().id(), local_session);
        }

        // A fresh app replica must also recover the images from a checkpoint
        // after both shared-memory names have ceased to exist.
        let mut bootstrap = Replica::new();
        assert_eq!(
            app.sync(source.id(), session, &mut bootstrap)
                .await
                .unwrap(),
            SyncOutcome::Full,
        );
        for id in [71, 72] {
            bootstrap
                .session()
                .unwrap()
                .with_image(id, |image| {
                    assert_eq!(image.pixels, &[23, 89, 144, 255]);
                })
                .unwrap();
        }
        app.input(source.id(), session, Uuid::new_v4(), b"delete\n".to_vec())
            .await
            .unwrap();
        loop {
            app.watch(source.id(), session, &mut replica).await.unwrap();
            if [71, 72]
                .into_iter()
                .all(|id| replica.session().unwrap().with_image(id, |_| ()).is_err())
            {
                break;
            }
            assert!(
                !replica.is_complete(),
                "source exited before deleting the images"
            );
        }
        assert_eq!(replica.session().unwrap().id(), local_session);
        app.release(source.id(), session).await.unwrap();
        app.close().await;
        broker_owner.close().await;
        broker.shutdown().await.unwrap();
        publication.shutdown().await.unwrap();
        publisher.close().await;
        source_owner.close().await;
        source.shutdown().await.unwrap();
    })
    .await
    .expect("device broker image flow deadline");
}
