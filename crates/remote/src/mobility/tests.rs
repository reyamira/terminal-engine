use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    sync::Arc,
    time::Duration,
};

use super::*;
use crate::{Access, Host, SecretKey, target::LeaseState};

#[cfg(feature = "device")]
mod device;

fn host() -> Result<Arc<Host>> {
    Ok(Arc::new(Host::from_commands(
        &[vec!["/bin/cat".into()]],
        Default::default(),
    )?))
}

fn session_id() -> SessionId {
    serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap()
}

#[tokio::test]
async fn persisted_selection_reattaches_read_only_and_inspects_offline() -> Result<()> {
    let host = host()?;
    let local = || Target::local(host.clone(), Access::ALL);
    let reference = SessionRef {
        owner: SecretKey::generate().public(),
        session: local().sessions().await?[0],
    };
    let mut original = reference.attach(local()).await?;
    original.claim().await?;
    original.resize(94, 28).await?;
    original.sync().await?;
    let directory = tempfile::tempdir()?;
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
    let path = directory.path().join("session.json");
    SessionRecord::capture(reference, &original)?.save(&path)?;
    original.close().await?;
    drop(original);

    let saved = SessionRecord::load(&path)?;
    assert_eq!(saved.reference, reference);
    assert_eq!(saved.offline.as_ref().unwrap().columns, 94);
    assert_eq!(saved.offline.as_ref().unwrap().rows, 28);
    assert!(saved.reference.rediscover(&local()).await?);
    let mut restored = saved.reference.attach(local()).await?;
    assert_eq!(restored.lease(), LeaseState::Unclaimed);
    assert!(restored.send("must not replay").await.is_err());
    assert_eq!(restored.observation()?.session.columns, 94);
    restored.close().await
}

#[test]
fn private_storage_rejects_links_oversize_and_mixed_identity() -> Result<()> {
    let directory = tempfile::tempdir()?;
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
    let reference = SessionRef {
        owner: SecretKey::generate().public(),
        session: session_id(),
    };
    let path = directory.path().join("record.json");
    SessionRecord::new(reference).save(&path)?;
    let link = directory.path().join("link.json");
    symlink(&path, &link)?;
    assert!(SessionRecord::load(&link).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
    assert!(SessionRecord::load(&path).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    fs::OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(MAX_RECORD_BYTES + 1)?;
    assert!(SessionRecord::load(&path).is_err());
    let record = SessionRecord {
        reference,
        offline: Some(OfflineView {
            cursor: Cursor {
                session: session_id(),
                sequence: 0,
            },
            columns: 80,
            rows: 24,
            visible_text: String::new(),
            intelligence: Default::default(),
            exited: false,
            output_drained: false,
            exit_code: None,
        }),
    };
    assert!(record.save(&path).is_err());
    Ok(())
}

#[tokio::test]
async fn automatic_sync_follows_events_and_cancels_without_reclaim() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let host = host()?;
        let local = || Target::local(host.clone(), Access::ALL);
        let id = local().sessions().await?[0];
        let mut writer = local().attach(id).await?;
        writer.claim().await?;
        let observer = local().attach(id).await?;
        let (mut synchronizer, signal) = Synchronizer::new(observer);
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let run = synchronizer.run(&cancel, |target, state| {
            if matches!(state, SynchronizationState::Synchronized(_))
                && target.observation().unwrap().session.columns == 101
            {
                stop.cancel();
            }
        });
        let update = async {
            signal.notify(RecoveryEvent::Wake);
            writer.resize(101, 29).await
        };
        let (run, update) = tokio::join!(run, update);
        run?;
        update?;
        assert_eq!(synchronizer.target().lease(), LeaseState::Unclaimed);
        assert_eq!(synchronizer.target().observation()?.session.columns, 101);
        writer.close().await?;
        synchronizer.target_mut().close().await
    })
    .await
    .expect("replica synchronization did not observe the resize")
}

#[tokio::test]
async fn explicit_handoff_never_reclaims_and_successor_acknowledges() -> Result<()> {
    let host = host()?;
    let local = || Target::local(host.clone(), Access::ALL);
    let id = local().sessions().await?[0];
    let mut first = local().attach(id).await?;
    let mut successor = local().attach(id).await?;
    first.claim().await?;
    let participant = successor.collaboration().await?.you;
    let snapshot = first.handoff(participant).await?;
    assert_eq!(snapshot.writer, Some(participant));
    assert_eq!(first.lease(), LeaseState::Unclaimed);
    assert_eq!(successor.lease(), LeaseState::Unclaimed);
    assert!(first.send("former writer").await.is_err());
    assert!(successor.send("not acknowledged").await.is_err());
    successor.claim().await?;
    successor.resize(88, 25).await?;
    first.resume().await?;
    assert_eq!(first.lease(), LeaseState::Unclaimed);
    assert_eq!(first.observation()?.session.columns, 88);
    assert!(first.claim().await.is_err());
    successor.close().await?;
    first.close().await
}

#[tokio::test]
async fn authenticated_reference_and_reconnect_never_restore_writer() -> Result<()> {
    use crate::{Network, Server};
    tokio::time::timeout(Duration::from_secs(3), async {
        let key = SecretKey::generate();
        let host = Host::from_commands(&[vec!["/bin/cat".into()]], Default::default())?;
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            host,
            [(key.public(), Access::ALL)].into_iter().collect(),
            None,
        )
        .await?;
        let result = async {
            let target = Target::remote(Network::direct(key.clone()), server.addr()).await?;
            let reference = SessionRef {
                owner: server.addr().id,
                session: target.sessions().await?[0],
            };
            let wrong = SessionRef {
                owner: SecretKey::generate().public(),
                ..reference
            };
            assert!(wrong.rediscover(&target).await.is_err());
            let mut writer = reference.attach(target).await?;
            writer.claim().await?;
            writer.reconnect().await?;
            assert_eq!(writer.lease(), LeaseState::Uncertain);
            assert!(writer.send("never reclaim").await.is_err());
            writer.claim().await?;
            writer.resize(86, 27).await?;
            writer.close().await?;
            let target = Target::remote(Network::direct(key), server.addr()).await?;
            let mut restored = reference.attach(target).await?;
            assert_eq!(restored.lease(), LeaseState::Unclaimed);
            assert_eq!(restored.observation()?.session.columns, 86);
            restored.close().await
        }
        .await;
        server.shutdown().await;
        result
    })
    .await
    .expect("direct reattachment did not complete")
}
