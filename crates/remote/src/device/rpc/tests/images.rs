use super::*;
use crate::{
    Access, Change, Cursor, Delta, Host, Network, Response, Server, Update,
    device::{Config, Contact, Device, registry},
};
use base64::Engine;
use std::{collections::HashMap, future::Future, io::Write, sync::Arc};
use terminal_engine::{ImagePolicy, Session, SessionOptions};
use tokio::sync::Notify;

struct ImageHost {
    host: Arc<Host>,
    owner: crate::EmbeddedHost,
    sessions: HashMap<SessionId, Session>,
    wake: Arc<Notify>,
    session: SessionId,
}

impl ImageHost {
    fn new() -> Self {
        let source = Session::replay(
            SessionOptions::default()
                .with_image_policy(ImagePolicy::default().with_shared_memory_access(true)),
        )
        .unwrap();
        let session = source.id();
        let mut sessions = HashMap::from([(session, source)]);
        let wake = Arc::new(Notify::new());
        let notify = wake.clone();
        let (host, mut owner) = Host::embedded_with_waker(Arc::new(move || notify.notify_one()));
        owner.share(&mut sessions, session).unwrap();
        Self {
            host: Arc::new(host),
            owner,
            sessions,
            wake,
            session,
        }
    }

    async fn run<F: Future>(&mut self, future: F) -> F::Output {
        tokio::pin!(future);
        loop {
            tokio::select! {
                result = &mut future => return result,
                _ = self.wake.notified() => self.owner.pump(&mut self.sessions).unwrap(),
            }
        }
    }

    fn image_output(&mut self) -> Vec<u8> {
        let mut object = tempfile::Builder::new()
            .prefix("terminal-engine-legacy-")
            .tempfile_in("/dev/shm")
            .unwrap();
        object.write_all(&[23, 89, 144, 255]).unwrap();
        let name = format!("/{}", object.path().file_name().unwrap().to_str().unwrap());
        let payload = base64::engine::general_purpose::STANDARD.encode(name.as_bytes());
        let bytes = format!("\x1b_Ga=T,t=s,f=32,s=1,v=1,i=71,q=2;{payload}\x1b\\").into_bytes();
        self.sessions
            .get_mut(&self.session)
            .unwrap()
            .feed(&bytes)
            .unwrap();
        assert!(
            !object.path().exists(),
            "source did not acquire shared memory"
        );
        bytes
    }
}

fn update(response: Response) -> Update {
    let Response::Update(update) = response else {
        panic!("expected terminal update: {response:?}")
    };
    update
}

fn assert_image_output(response: Response, since: Cursor, bytes: &[u8], images: bool) {
    let update = update(response);
    assert_eq!(update.cursor.session, since.session);
    assert_eq!(update.cursor.sequence, since.sequence + 1);
    let Change::Delta(events) = update.change else {
        panic!("image output lost its delta cursor")
    };
    match events.as_slice() {
        [Delta::OutputWithImages(output)] if images => assert_eq!(output, bytes),
        [Delta::Output(output)] if !images => assert_eq!(output, bytes),
        events => panic!("wrong image support ({images}): {events:?}"),
    }
}

async fn local_response(
    client: &DeviceClient,
    alpn: &[u8],
    host: EndpointId,
    session: SessionId,
    request: Request,
    management: bool,
) -> Response {
    let conn = client
        .endpoint
        .connect(client.local_addr(), alpn)
        .await
        .unwrap();
    assert_eq!(conn.alpn(), alpn);
    let rpc = irpc::Client::<LocalProtocol>::boxed(conn.clone());
    let mut parts = if management {
        rpc.server_streaming(
            Manage(
                serde_json::to_vec(&Control::Remote {
                    host,
                    session: Some(session),
                    request,
                })
                .unwrap(),
            ),
            2,
        )
        .await
        .unwrap()
    } else {
        rpc.server_streaming(
            Terminal {
                host,
                session: Some(session),
                request,
            },
            2,
        )
        .await
        .unwrap()
    };
    let mut bytes = Vec::new();
    loop {
        match parts.recv().await.unwrap().unwrap() {
            Part::Data(part) => bytes.extend(part),
            Part::End(part) => {
                bytes.extend(part);
                conn.close(0u32.into(), b"complete");
                return serde_json::from_slice(&bytes).unwrap();
            }
            part => panic!("unexpected local reply: {part:?}"),
        }
    }
}

#[tokio::test]
async fn legacy_local_rpc_downgrades_image_output_on_both_request_encodings() {
    timeout(Duration::from_secs(10), async {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("device");
        registry::initialize(&dir).unwrap();
        let device = Device::start(&dir, Config::default()).await.unwrap();
        let owner = DeviceClient::new(
            device.local_addr().clone(),
            crate::read_key(&dir.join("owner.key")).unwrap(),
        )
        .await
        .unwrap();
        let mut source = ImageHost::new();
        let session = source.session;
        let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
        let server = Server::on_shared_endpoint(
            endpoint.clone(),
            source.host.clone(),
            [(device.id(), Access::ALL)].into(),
            None,
        )
        .unwrap();
        owner
            .call(Control::Remember {
                id: endpoint.id(),
                contact: Contact {
                    name: "image source".into(),
                    addr: server.addr(),
                },
            })
            .await
            .unwrap();
        let since = update(
            source
                .run(owner.remote(endpoint.id(), Some(session), Request::Sync { since: None }))
                .await
                .unwrap(),
        )
        .cursor;
        let bytes = source.image_output();
        for alpn in [
            LOCAL,
            TYPED_LOCAL,
            ENGINE_LOCAL,
            REMOTE_LOCAL,
            INPUT_LOCAL,
            INPUT_IMAGES_LOCAL,
        ] {
            for management in [false, true] {
                for request in [
                    Request::Sync { since: Some(since) },
                    Request::Watch { since },
                ] {
                    let response = source
                        .run(local_response(
                            &owner,
                            alpn,
                            endpoint.id(),
                            session,
                            request,
                            management,
                        ))
                        .await;
                    assert_image_output(response, since, &bytes, alpn == INPUT_IMAGES_LOCAL);
                }
            }
        }
        owner.close().await;
        source.run(device.shutdown()).await.unwrap();
        source.run(server.shutdown()).await;
        endpoint.close().await;
    })
    .await
    .expect("legacy local image compatibility deadline");
}

#[tokio::test]
async fn publisher_fallback_downgrades_ordered_and_watch_image_output() {
    timeout(Duration::from_secs(10), async {
        for alpn in [
            LOCAL,
            TYPED_LOCAL,
            ENGINE_LOCAL,
            REMOTE_LOCAL,
            INPUT_LOCAL,
            INPUT_IMAGES_LOCAL,
        ] {
            let daemon = loopback(SecretKey::generate()).await.unwrap();
            daemon.set_alpns(vec![alpn.to_vec()]);
            let client = DeviceClient::new(daemon.addr(), SecretKey::generate())
                .await
                .unwrap();
            let mut source = ImageHost::new();
            let session = source.session;
            let publishing = client.publish(source.host.clone(), vec![session]);
            let registration = async {
                let conn = daemon.accept().await.unwrap().await.unwrap();
                assert_eq!(conn.alpn(), alpn);
                let Some(LocalMessage::Publish(message)) =
                    read_request::<LocalProtocol>(&conn).await.unwrap()
                else {
                    panic!("expected publisher registration")
                };
                assert_eq!(message.inner.0, [session]);
                message.tx.send(true).await.unwrap();
                conn
            };
            let (publication, conn) = source
                .run(async { tokio::join!(publishing, registration) })
                .await;
            let publication = publication.unwrap();
            let (mut ordered, attachment, since) = source
                .run(async {
                    let mut wire = crate::network::open(&conn).await.unwrap();
                    crate::network::send(
                        &mut wire,
                        &super::super::super::provider::Open::Attach {
                            session,
                            peer: daemon.id(),
                            access: Access::ALL,
                        },
                    )
                    .await
                    .unwrap();
                    let attachment = crate::network::receive::<Option<crate::Uuid>>(&mut wire)
                        .await
                        .unwrap()
                        .unwrap();
                    crate::network::send(&mut wire, &Some(Request::Sync { since: None }))
                        .await
                        .unwrap();
                    let since = update(crate::network::receive(&mut wire).await.unwrap()).cursor;
                    (wire, attachment, since)
                })
                .await;
            let bytes = source.image_output();
            let ordered_response = source
                .run(async {
                    crate::network::send(&mut ordered, &Some(Request::Sync { since: Some(since) }))
                        .await
                        .unwrap();
                    crate::network::receive(&mut ordered).await.unwrap()
                })
                .await;
            assert_image_output(ordered_response, since, &bytes, alpn == INPUT_IMAGES_LOCAL);
            let watch_response = source
                .run(async {
                    let mut wire = crate::network::open(&conn).await.unwrap();
                    crate::network::send(
                        &mut wire,
                        &super::super::super::provider::Open::Watch {
                            attachment,
                            since,
                            visible: false,
                        },
                    )
                    .await
                    .unwrap();
                    crate::network::receive(&mut wire).await.unwrap()
                })
                .await;
            assert_image_output(watch_response, since, &bytes, alpn == INPUT_IMAGES_LOCAL);
            source
                .run(async {
                    crate::network::send(&mut ordered, &None::<Request>)
                        .await
                        .unwrap();
                    crate::network::receive::<()>(&mut ordered).await.unwrap();
                })
                .await;
            conn.close(0u32.into(), b"complete");
            source.run(publication.shutdown()).await.unwrap();
            client.close().await;
            daemon.close().await;
        }
    })
    .await
    .expect("publisher fallback image compatibility deadline");
}
