use super::*;
use std::{collections::HashMap, time::Duration};
use terminal_engine::Session;
use tokio::sync::Notify;

async fn until(
    status: &mut watch::Receiver<ManagedStatus>,
    ready: impl Fn(&ManagedStatus) -> bool,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if ready(&status.borrow_and_update()) {
                return;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("managed lifecycle deadline");
}

#[tokio::test(flavor = "current_thread")]
async fn startup_failure_wakes_owner_and_waits_for_owner_cleanup() {
    let base = tempfile::tempdir().unwrap();
    let wake = Arc::new(Notify::new());
    let notified = wake.clone();
    let mut managed = ManagedHost::with_waker(
        base.path().join("uninitialized"),
        Config::default(),
        Arc::new(move || notified.notify_one()),
    )
    .unwrap();
    let mut status = managed.subscribe();
    until(&mut status, |s| {
        matches!(s, ManagedStatus::Stopping { error: Some(_) })
    })
    .await;
    tokio::time::timeout(Duration::from_secs(1), wake.notified())
        .await
        .unwrap();
    assert!(managed.signals.owner_done.lock().unwrap().is_some());
    assert!(matches!(managed.status(), ManagedStatus::Stopping { .. }));
    managed
        .pump(&mut HashMap::<SessionId, Session>::new())
        .unwrap();
    assert!(managed.signals.owner_done.lock().unwrap().is_none());
    assert!(managed.wait_stopped().await.is_err());
    // Runtime startup failure also releases the stable device lock.
    drop(super::super::lock(&base.path().join("uninitialized")).unwrap());
}

#[tokio::test(flavor = "current_thread")]
async fn cancellation_wakes_idle_direct_owner_before_runtime_teardown() {
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("device");
    super::super::registry::initialize(&path).unwrap();
    let wake = Arc::new(Notify::new());
    let notified = wake.clone();
    let mut managed = ManagedHost::with_waker(
        path.clone(),
        Config::default(),
        Arc::new(move || notified.notify_one()),
    )
    .unwrap();
    let mut source = Session::replay(Default::default()).unwrap();
    source.start_recording(Default::default()).unwrap();
    let id = source.id();
    let mut sessions = HashMap::from([(id, source)]);
    managed.share(&mut sessions, id).unwrap();
    let mut status = managed.subscribe();
    until(&mut status, |s| matches!(s, ManagedStatus::Running { .. })).await;
    // Consume the startup wake, then require a fresh wake without terminal traffic.
    wake.notified().await;
    managed.cancellation_token().cancel();
    tokio::time::timeout(Duration::from_secs(1), wake.notified())
        .await
        .unwrap();
    until(&mut status, |s| matches!(s, ManagedStatus::Stopping { .. })).await;
    assert!(managed.signals.owner_done.lock().unwrap().is_some());
    assert!(path.join("control.json").exists());
    managed.pump(&mut sessions).unwrap();
    managed.wait_stopped().await.unwrap();
    assert!(sessions[&id].is_recording());
    sessions
        .get_mut(&id)
        .unwrap()
        .feed(b"still owned locally")
        .unwrap();
    assert!(!path.join("control.json").exists());
    drop(super::super::lock(&path).unwrap());
}

#[tokio::test(flavor = "current_thread")]
async fn scheduler_identity_is_enforced_and_drop_acknowledges_shutdown() {
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("device");
    super::super::registry::initialize(&path).unwrap();
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(Default::default()).unwrap())
        .unwrap();
    let mut managed = ManagedHost::with_scheduler(path, Config::default(), &scheduler).unwrap();
    let mut other = Scheduler::default();
    let other_id = other
        .insert(Session::replay(Default::default()).unwrap())
        .unwrap();
    assert!(matches!(
        managed.share(&mut other, other_id),
        Err(Error::Invalid(_))
    ));
    managed.share(&mut scheduler, id).unwrap();
    let mut status = managed.subscribe();
    until(&mut status, |s| matches!(s, ManagedStatus::Running { .. })).await;
    drop(managed);
    until(&mut status, |s| {
        matches!(s, ManagedStatus::Stopped { error: None })
    })
    .await;
    assert!(scheduler.session(id).is_some());
    assert!(other.session(other_id).is_some());
}
