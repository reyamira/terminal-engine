use std::{sync::Arc, time::Duration};
use terminal_engine_remote::{
    Access, Host, InputStatus, Network, Result, SecretKey, Server, SyncOutcome,
    target::{LeaseState, Target},
};

fn host() -> Result<Host> {
    Host::from_commands(&[vec!["/bin/cat".into()]], Default::default())
}

async fn exercise(first: Target, second: Target) -> Result<()> {
    let id = first.sessions().await?[0];
    let mut writer = first.attach(id).await?;
    let mut observer = second.attach(id).await?;
    assert!(writer.send("no claim").await.is_err());
    writer.claim().await?;
    writer.resume().await?;
    assert_eq!(writer.lease(), LeaseState::Held);
    assert!(matches!(
        observer.claim().await,
        Err(terminal_engine_remote::Error::WriterOwned)
    ));
    assert_eq!(observer.lease(), LeaseState::Unclaimed);
    assert!(observer.resize(93, 26).await.is_err());
    observer.sync().await?;
    writer.resize(91, 25).await?;
    while observer.observation()?.session.columns != 91 {
        observer.watch().await?;
    }
    let (input_id, status) = writer.send("session-owned\n").await?;
    assert!(matches!(status, InputStatus::Accepted { .. }));
    assert!(matches!(
        writer.receipt(input_id).await?,
        InputStatus::Accepted { .. }
    ));
    while !observer
        .observation()?
        .visible_text
        .contains("session-owned")
    {
        observer.watch().await?;
    }
    assert_eq!(observer.replica().cursor().unwrap().session, id);
    let export = writer
        .artifact_export(terminal_engine_remote::artifact::Kind::Checkpoint)
        .await?;
    let chunk = writer.artifact_range(&export, 0).await?;
    export.verify_range(&chunk)?;
    assert_eq!(writer.lease(), LeaseState::Held);
    writer.release().await?;
    observer.claim().await?;
    assert!(writer.send("old lease").await.is_err());
    observer.resize(81, 23).await?;
    let refresh = writer.observe().await?;
    assert_eq!(refresh.outcome, SyncOutcome::Delta);
    assert_eq!(refresh.observation.session.rows, 23);
    observer.close().await?;
    assert!(observer.observe().await.is_err());
    writer.close().await
}

#[tokio::test]
async fn local_and_quic_targets_share_one_writer_contract() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let local = Arc::new(host()?);
        exercise(
            Target::local(local.clone(), Access::ALL),
            Target::local(local, Access::ALL),
        )
        .await?;
        let keys = [SecretKey::generate(), SecretKey::generate()];
        let peers = keys.iter().map(|key| (key.public(), Access::ALL)).collect();
        let server =
            Server::bind(Network::direct(SecretKey::generate()), host()?, peers, None).await?;
        let [a, b] = keys;
        let first = Target::remote(Network::direct(a), server.addr()).await?;
        let second = Target::remote(Network::direct(b), server.addr()).await?;
        let result = exercise(first, second).await;
        server.shutdown().await;
        result
    })
    .await
    .expect("owner or network did not report progress")
}

#[tokio::test]
async fn dropping_a_local_writer_releases_only_its_attachment() -> Result<()> {
    let host = Arc::new(host()?);
    let local = || Target::local(host.clone(), Access::ALL);
    let id = local().sessions().await?[0];
    let identity = SecretKey::generate();
    let app = || Target::local_as(host.clone(), Access::ALL, &identity);
    let mut first = app().attach(id).await?;
    let mut second = local().attach(id).await?;
    first.claim().await?;
    let writer = host.writer(id).await?.expect("missing claimed writer");
    let (operation, _) = first.send("recover\n").await?;
    drop(first);
    assert_eq!(host.writer(id).await?, None);
    second.claim().await?;
    assert_ne!(host.writer(id).await?.unwrap(), writer);
    assert!(matches!(
        second.receipt(operation).await?,
        InputStatus::Unknown
    ));
    let mut restored = app().attach(id).await?;
    assert!(matches!(
        restored.receipt(operation).await?,
        InputStatus::Accepted { .. }
    ));
    assert_eq!(restored.lease(), LeaseState::Unclaimed);
    restored.close().await?;
    second.resize(112, 30).await?;
    let mut viewer = Target::local(host, Access::READ_ONLY).attach(id).await?;
    assert!(viewer.claim().await.is_err());
    assert_eq!(viewer.observe().await?.observation.session.columns, 112);
    second.close().await
}

#[tokio::test]
async fn embedded_owner_keeps_private_sessions_and_survives_a_local_detach() -> Result<()> {
    use std::collections::HashMap;
    use terminal_engine::Session;
    use tokio::sync::Notify;
    let wake = Arc::new(Notify::new());
    let notify = wake.clone();
    let (host, mut owner) = Host::embedded_with_waker(Arc::new(move || notify.notify_one()));
    let mut shared = Session::replay(Default::default()).unwrap();
    shared.feed(b"owner text").unwrap();
    let id = shared.id();
    let private = Session::replay(Default::default()).unwrap();
    let mut sessions = HashMap::from([(id, shared), (private.id(), private)]);
    owner.share(&mut sessions, id)?;
    let target = Target::local(Arc::new(host), Access::READ_ONLY);
    let client = async move {
        assert_eq!(target.sessions().await?, vec![id]);
        let mut reader = target.attach(id).await?;
        assert!(reader.observation()?.visible_text.contains("owner text"));
        assert!(reader.checkpoint().await.is_err());
        reader.close().await
    };
    let drive = async {
        tokio::pin!(client);
        loop {
            tokio::select! {
                result = &mut client => return result,
                _ = wake.notified() => { owner.pump(&mut sessions)?; }
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(3), drive)
        .await
        .expect("missed owner wake")?;
    sessions.get_mut(&id).unwrap().feed(b" still live").unwrap();
    assert!(
        sessions[&id]
            .screen_text()
            .unwrap()
            .contains("owner text still live")
    );
    Ok(())
}
