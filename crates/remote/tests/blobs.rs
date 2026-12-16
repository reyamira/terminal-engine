#![cfg(feature = "blobs")]

use std::{
    io::{Read, Seek, Write},
    process::Command,
    time::Duration,
};
use terminal_engine_remote::{
    Access, CHUNK, Client, Host, Launch, Network, Request, Response, SecretKey, Server,
    artifact::{Kind, Manifest},
};

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

fn recording_host() -> terminal_engine_remote::Result<Host> {
    let producer = || {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf '%070000d' 0"]);
        Launch {
            command,
            options: Default::default(),
            history: None,
        }
    };
    Host::with_recording(vec![producer(), producer()])
}

async fn recorded(client: &Client) -> Result<(Manifest, terminal_engine_remote::SessionId)> {
    let Response::Sessions(sessions) = client.call(Request::List).await? else {
        panic!("session list")
    };
    client
        .call(Request::Attach {
            session: sessions[0],
        })
        .await?;
    let mut request = Request::Sync { since: None };
    loop {
        let Response::Update(update) = client.call(request).await? else {
            panic!("session update")
        };
        if update.drained {
            return Ok((client.artifact_export(Kind::Recording).await?, sessions[1]));
        }
        request = Request::Watch {
            since: update.cursor,
        };
    }
}

#[tokio::test]
async fn direct_blobs_resume_verify_and_keep_artifacts_attachment_private() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let key = SecretKey::generate();
        let reader_key = SecretKey::generate();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            recording_host()?,
            [
                (key.public(), Access::ALL),
                (reader_key.public(), Access::READ_ONLY),
            ]
            .into(),
            None,
        )
        .await?;
        let client = Client::connect(Network::direct(key.clone()), server.addr()).await?;
        let (manifest, other) = recorded(&client).await?;
        assert!(manifest.size > 2 * CHUNK as u64);
        let first = client.artifact_range(&manifest, 0).await?;
        let mut file = tempfile::tempfile()?;
        file.write_all(&first.bytes)?;
        file.write_all(&vec![0; CHUNK])?;
        client.disconnect().await;
        client.reconnect().await?;
        client.download_artifact_blobs(&manifest, &mut file).await?;
        file.rewind()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        manifest.verify(&bytes)?;
        terminal_engine::recording::Recording::from_json(&bytes)?;

        let mut corrupt = manifest.clone();
        corrupt.chunks[0].0[0] ^= 1;
        let mut rejected = tempfile::tempfile()?;
        assert!(
            client
                .download_artifact_blobs(&corrupt, &mut rejected)
                .await
                .is_err()
        );
        assert_eq!(rejected.metadata()?.len(), 0);
        // A failed independent transfer must not poison the ordered stream.
        assert!(matches!(
            client.call(Request::List).await?,
            Response::Sessions(_)
        ));

        client.call(Request::Attach { session: other }).await?;
        assert!(
            client
                .download_artifact_blobs(&manifest, &mut rejected)
                .await
                .is_err()
        );
        assert_eq!(rejected.metadata()?.len(), 0);
        let reader = Client::connect(Network::direct(reader_key), server.addr()).await?;
        reader
            .call(Request::Attach {
                session: manifest.session,
            })
            .await?;
        assert!(
            reader
                .download_artifact_blobs(&manifest, &mut rejected)
                .await
                .is_err()
        );
        assert_eq!(rejected.metadata()?.len(), 0);
        client
            .call(Request::Attach {
                session: manifest.session,
            })
            .await?;
        server.set_access(key.public(), None);
        assert!(
            client
                .download_artifact_blobs(&manifest, &mut rejected)
                .await
                .is_err()
        );
        assert!(
            Client::connect(Network::direct(key), server.addr())
                .await
                .is_err()
        );
        reader.close().await;
        client.close().await;
        server.shutdown().await;
        Result::<()>::Ok(())
    })
    .await
    .expect("blob acceptance deadline")
    .unwrap();
}

#[cfg(feature = "device")]
#[tokio::test]
async fn device_endpoint_blobs_follow_scoped_grants_and_expiry() {
    use terminal_engine_remote::device::Grant;
    tokio::time::timeout(Duration::from_secs(8), async {
        let key = SecretKey::generate();
        let endpoint = Network::direct(SecretKey::generate()).bind().await?;
        let (pair, _pairs) = tokio::sync::mpsc::channel(1);
        let server = Server::on_endpoint(
            endpoint,
            recording_host()?,
            [(
                key.public(),
                Grant {
                    access: Access::ALL,
                    session: None,
                    expires: None,
                },
            )]
            .into(),
            None,
            pair,
        );
        let app_endpoint = Network::direct(key.clone()).bind().await?;
        let client = Client::connect_on(app_endpoint.clone(), server.addr()).await?;
        let (manifest, other) = recorded(&client).await?;
        server.set_grant(
            key.public(),
            Some(Grant {
                access: Access::ALL,
                session: Some(manifest.session),
                expires: None,
            }),
        );
        client.reconnect().await?;
        let mut file = tempfile::tempfile()?;
        client.download_artifact_blobs(&manifest, &mut file).await?;
        file.rewind()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        manifest.verify(&bytes)?;

        server.set_grant(
            key.public(),
            Some(Grant {
                access: Access::READ_ONLY,
                session: Some(manifest.session),
                expires: None,
            }),
        );
        client.reconnect().await?;
        let mut rejected = tempfile::tempfile()?;
        assert!(
            client
                .download_artifact_blobs(&manifest, &mut rejected)
                .await
                .is_err()
        );
        server.set_grant(
            key.public(),
            Some(Grant {
                access: Access::ALL,
                session: Some(other),
                expires: None,
            }),
        );
        let wrong = Client::connect_on(app_endpoint.clone(), server.addr()).await?;
        wrong.call(Request::Attach { session: other }).await?;
        assert!(
            wrong
                .download_artifact_blobs(&manifest, &mut rejected)
                .await
                .is_err()
        );
        assert_eq!(rejected.metadata()?.len(), 0);
        server.set_grant(
            key.public(),
            Some(Grant {
                access: Access::ALL,
                session: Some(other),
                expires: Some(terminal_engine_remote::device::now()),
            }),
        );
        assert!(
            wrong
                .download_artifact_blobs(&manifest, &mut rejected)
                .await
                .is_err()
        );
        assert!(
            Client::connect_on(app_endpoint.clone(), server.addr())
                .await
                .is_err()
        );
        wrong.close().await;
        client.close().await;
        app_endpoint.close().await;
        server.shutdown().await;
        Result::<()>::Ok(())
    })
    .await
    .expect("device blob acceptance deadline")
    .unwrap();
}
