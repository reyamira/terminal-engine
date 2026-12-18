use super::*;
use crate::{Access, Host, Replica, SyncOutcome};
use std::{
    future::Future,
    pin::pin,
    sync::Arc,
    task::{Context, Waker},
};

async fn local() -> Result<TargetControl> {
    let host = Host::from_commands(&[vec!["/bin/cat".into()]], Default::default())?;
    let target = Target::local(Arc::new(host), Access::ALL);
    let session = target.sessions().await?[0];
    target.attach_control(session).await
}

#[tokio::test]
async fn rejected_submissions_preserve_only_earlier_uncertain_evidence() -> Result<()> {
    let mut control = local().await?;
    control.claim().await?;
    let previous = Uuid::new_v4();
    control.input(previous, b"accepted".to_vec()).await?;
    // Model a lost acknowledgement before a later, unrelated submission.
    control.uncertain_input = Some(previous);
    control.input(Uuid::new_v4(), b"later".to_vec()).await?;
    assert_eq!(control.uncertainty_id(), Some(previous));
    assert!(matches!(
        control
            .input(Uuid::new_v4(), vec![b'x'; crate::MAX_INPUT + 1])
            .await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(control.uncertainty_id(), Some(previous));
    control.receipt(previous).await?;
    assert_eq!(control.uncertainty_id(), None);
    control.claim().await?;
    assert!(matches!(
        control
            .input(Uuid::new_v4(), vec![b'x'; crate::MAX_INPUT + 1])
            .await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(control.uncertainty_id(), None);
    control.close().await
}

#[tokio::test]
async fn cancelled_subscription_preserves_control_and_caller_owned_replica() -> Result<()> {
    let mut control = local().await?;
    let mut replica = Replica::new();
    assert_eq!(replica.apply(control.sync(None).await?)?, SyncOutcome::Full);
    control.claim().await?;
    let cursor = replica.cursor().unwrap();
    {
        let mut subscription = pin!(control.watch(cursor));
        assert!(
            subscription
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert_eq!(control.lease(), LeaseState::Held);
    assert_eq!(replica.cursor(), Some(cursor));
    control.resize(91, 27).await?;
    replica.apply(control.sync(Some(cursor)).await?)?;
    assert_eq!(replica.observation()?.session.columns, 91);
    control.close().await
}

#[tokio::test]
async fn explicit_receipt_resolves_only_its_id_and_reconnect_never_reclaims() -> Result<()> {
    let mut control = local().await?;
    control.claim().await?;
    let id = Uuid::new_v4();
    assert!(matches!(
        control.input(id, b"once\n".to_vec()).await?,
        InputStatus::Accepted { .. }
    ));
    // Model an acknowledgement lost after host acceptance, without resubmitting input.
    control.uncertain_input = Some(id);
    control.lease = LeaseState::Uncertain;
    assert!(matches!(
        control.receipt(Uuid::new_v4()).await?,
        InputStatus::Unknown
    ));
    assert_eq!(control.uncertainty_id(), Some(id));
    control.reconnect().await?;
    assert_eq!(control.lease(), LeaseState::Unclaimed);
    assert_eq!(control.uncertainty_id(), Some(id));
    assert!(matches!(
        control.focus(Uuid::new_v4(), true).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        control
            .paste(Uuid::new_v4(), b"never".to_vec(), false)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        control.receipt(id).await?,
        InputStatus::Accepted { .. }
    ));
    assert_eq!(control.uncertainty_id(), None);
    assert_eq!(control.lease(), LeaseState::Unclaimed);
    control.close().await
}

#[tokio::test]
async fn extracting_replica_client_keeps_the_same_attachment_and_authority() -> Result<()> {
    let control = local().await?;
    let mut client = super::super::TargetClient::from_control(control);
    client.sync().await?;
    client.claim().await?;
    let session = client.session_id();
    let mut control = client.into_control();
    assert_eq!(control.session_id(), session);
    control.resize(87, 26).await?;
    assert_eq!(control.lease(), LeaseState::Held);
    control.close().await
}

#[tokio::test]
async fn persistent_readers_share_commands_and_revocation_never_restores_a_writer() -> Result<()> {
    let mut control = local().await?;
    let reader = control.reader();
    let mut replica = Replica::new();
    replica.apply(reader.sync(None).await?)?;
    control.claim().await?;
    let room = reader.collaboration().await?;
    let updates = reader.clone();
    let cursor = replica.cursor().unwrap();
    let update = tokio::spawn(async move { updates.watch(cursor).await });
    let rooms = reader.clone();
    let membership =
        tokio::spawn(async move { rooms.watch_collaboration(Some(room.cursor)).await });
    control.resize(94, 29).await?;
    replica.apply(update.await.unwrap()?)?;
    assert_eq!(replica.observation()?.session.columns, 94);
    control.release().await?;
    let revoked = membership.await.unwrap()?;
    // Apply a queued revocation after an earlier local writer acknowledgement.
    control.lease = LeaseState::Held;
    control.observe_collaboration(&revoked)?;
    assert_eq!(control.lease(), LeaseState::Unclaimed);
    control.receipt(Uuid::new_v4()).await?;
    assert_eq!(control.lease(), LeaseState::Unclaimed);
    let latest = reader.sync(replica.cursor()).await?;
    replica.apply(latest)?;
    let cursor = replica.cursor().unwrap();
    let pending = tokio::spawn(async move { reader.watch(cursor).await });
    control.close().await?;
    assert!(matches!(
        pending.await.unwrap(),
        Err(Error::Disconnected(_))
    ));
    Ok(())
}
