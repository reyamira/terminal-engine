#![cfg(feature = "device")]

use serde_json::Value;
use std::{path::Path, time::Duration};
use terminal_engine_remote::{
    Access, Error, InputStatus, Replica, Request, Response, SecretKey, SessionId, Uuid,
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
async fn owner_admission_reports_effective_policy_without_app_access() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("device");
    let admission = terminal_engine_remote::device::AdmissionLimits {
        local_requests: 2,
        owner_requests: 1,
        pair_requests: 1,
        registry: registry::Limits {
            invitations: 2,
            guests: 1,
        },
    };
    let node = start(
        &directory,
        Config {
            admission,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(node.admission_limits(), admission);
    let state = control(&directory, Control::Status).await.unwrap();
    assert_eq!(state["admission"], serde_json::to_value(admission).unwrap());
    assert_eq!(
        state["server"],
        serde_json::to_value(node.server_config()).unwrap()
    );
    let application = app(&directory, &node, "app", false).await;
    assert!(matches!(
        application.call(Control::Status).await,
        Err(Error::Denied)
    ));
    application.close().await;
    node.shutdown().await.unwrap();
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
        let id = host.id();
        assert_eq!(a.hosts().await.unwrap()[&id], "workstation");
        let sessions = a.sessions(id).await.unwrap();
        let session = sessions[0];
        a.claim(id, session).await.unwrap();
        assert!(matches!(b.claim(id, session).await, Err(Error::Denied)));
        let contender = app(&d, &device, "other writer", true).await;
        let mut target = terminal_engine_remote::target::TargetClient::new(
            std::sync::Arc::new(contender),
            id,
            session,
        );
        assert!(matches!(target.claim().await, Err(Error::WriterOwned)));
        // A rejected client must not try to release the other app's writer.
        target.close().await.unwrap();
        let event = terminal_engine_remote::KeyInput {
            action: terminal_engine_remote::KeyAction::Press,
            physical_key: terminal_engine_remote::PhysicalKey::Unidentified,
            modifiers: 0,
            consumed_modifiers: 0,
            unshifted_codepoint: Some('é'),
            text: "é".into(),
            composing: false,
        };
        assert!(matches!(
            b.key(id, session, Uuid::new_v4(), event.clone()).await,
            Err(Error::Denied)
        ));
        // This crosses the real local IRPC transport, including Option<char>.
        let key_id = Uuid::new_v4();
        let InputStatus::Accepted { receipt: typed, .. } =
            a.key(id, session, key_id, event).await.unwrap()
        else {
            panic!("expected typed key receipt")
        };
        assert_eq!(typed.session_id, session);
        assert_eq!(typed.end - typed.start, "é".len() as u64);
        let InputStatus::Accepted {
            receipt: retained, ..
        } = a.receipt(id, session, key_id).await.unwrap()
        else {
            panic!("expected typed key evidence")
        };
        assert_eq!(retained, typed);
        let mut replica = Replica::new();
        b.sync(id, session, &mut replica).await.unwrap();
        assert!(matches!(
            b.sync(id, sessions[1], &mut replica).await,
            Err(Error::Invalid(_))
        ));
        a.resize(id, session, 90, 24).await.unwrap();
        b.watch(id, session, &mut replica).await.unwrap();
        assert_eq!(replica.session().unwrap().info().columns, 90);
        let input = Uuid::new_v4();
        let sent = a
            .input(id, session, input, b"hello\n".to_vec())
            .await
            .unwrap();
        assert!(matches!(sent, InputStatus::Accepted { .. }));
        assert!(matches!(
            a.receipt(id, session, input).await.unwrap(),
            InputStatus::Accepted { .. }
        ));
        a.release(id, session).await.unwrap();
        a.claim(id, session).await.unwrap();
        let reader = b.collaboration(id, session).await.unwrap();
        assert!(
            !reader
                .participants
                .iter()
                .find(|p| p.id == reader.you)
                .unwrap()
                .can_control
        );
        assert!(
            a.collaborate(
                id,
                session,
                terminal_engine_remote::collaboration::Command::Handoff {
                    participant: reader.you,
                }
            )
            .await
            .is_err()
        );
        let successor = std::sync::Arc::new(app(&d, &device, "handoff recipient", true).await);
        let mut successor_target =
            terminal_engine_remote::target::TargetClient::new(successor.clone(), id, session);
        let presence = successor_target.collaboration().await.unwrap();
        a.collaborate(
            id,
            session,
            terminal_engine_remote::collaboration::Command::Handoff {
                participant: presence.you,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            successor_target.lease(),
            terminal_engine_remote::target::LeaseState::Unclaimed
        );
        successor_target.close().await.unwrap();
        a.claim(id, session).await.unwrap();
        let presence = successor.collaboration(id, session).await.unwrap();
        a.collaborate(
            id,
            session,
            terminal_engine_remote::collaboration::Command::Handoff {
                participant: presence.you,
            },
        )
        .await
        .unwrap();
        control(&d, Control::RevokeApp { id: successor.id() })
            .await
            .unwrap();
        a.claim(id, session).await.unwrap();
        assert_eq!(b.sessions(id).await.unwrap(), sessions);
        let mut observer_target = terminal_engine_remote::target::TargetClient::new(
            std::sync::Arc::new(app(&d, &device, "closing observer", false).await),
            id,
            session,
        );
        observer_target.sync().await.unwrap();
        observer_target.close().await.unwrap();
        a.resize(id, session, 92, 24).await.unwrap();
        successor.close().await;
        #[cfg(feature = "directory")]
        assert!(matches!(b.directory(id).await, Err(Error::Denied)));
        control(&d, Control::RevokeApp { id: a.id() })
            .await
            .unwrap();
        assert!(a.sessions(id).await.is_err());
        assert_eq!(b.sessions(id).await.unwrap(), sessions);
        control(&h, Control::RevokeDevice { id: peer })
            .await
            .unwrap();
        assert!(b.sessions(id).await.is_err());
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

#[cfg(feature = "directory")]
#[tokio::test]
async fn directory_feed_isolates_hosts_and_ends_revoked_views() {
    use futures_util::StreamExt;
    use terminal_engine_remote::device::DirectoryUpdate;

    tokio::time::timeout(Duration::from_secs(15), async {
        let base = tempfile::tempdir().unwrap();
        let a = base.path().join("a");
        let b = base.path().join("b");
        let d = base.path().join("viewer");
        let config = || Config { directory: true, ..host_config() };
        let first = start(&a, config()).await;
        let second = start(&b, config()).await;
        let guest = start(&d, Config { directory: true, ..Default::default() }).await;
        let left = share(&a, &d).await;
        let right = share(&b, &d).await;
        let viewer = app(&d, &guest, "viewer", false).await;
        assert!(viewer.discover_sessions(&[first.id(), first.id()]).is_err());
        let mut feed = viewer.discover_sessions(&[first.id(), second.id()]).unwrap();
        let mut expected = std::collections::HashMap::from([
            (first.id(), left[0]), (second.id(), right[0]),
        ]);
        for _ in 0..2 {
            let DirectoryUpdate::Current(entry) = feed.next().await.unwrap() else {
                panic!("missing initial directory");
            };
            let reference = entry.references().next().unwrap();
            assert_eq!(entry.sessions, [reference.session]);
            assert_eq!(expected.remove(&reference.owner), Some(reference.session));
        }
        // Forget one route between reads. The other watch must remain operational.
        control(&d, Control::Forget { id: first.id() }).await.unwrap();
        assert!(matches!(feed.next().await,
            Some(DirectoryUpdate::Unavailable { host, error: Error::Denied }) if host == first.id()));
        control(&d, Control::RevokeApp { id: viewer.id() }).await.unwrap();
        assert!(matches!(feed.next().await,
            Some(DirectoryUpdate::Unavailable { host, error: Error::Denied }) if host == second.id()));
        assert!(feed.next().await.is_none());
        drop(feed);
        viewer.close().await;
        guest.shutdown().await.unwrap();
        first.shutdown().await.unwrap();
        second.shutdown().await.unwrap();
    }).await.expect("multi-host directory deadline");
}

#[cfg(feature = "directory")]
#[tokio::test]
async fn directory_requires_both_grants_and_never_substitutes_cached_authority() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let base = tempfile::tempdir().unwrap();
        let h = base.path().join("host");
        let d = base.path().join("guest");
        let host = start(
            &h,
            Config {
                directory: true,
                ..host_config()
            },
        )
        .await;
        let guest = start(
            &d,
            Config {
                directory: true,
                ..Default::default()
            },
        )
        .await;
        let id = host.id();
        // This test changes permanent grants. A temporary guest cannot widen its scope.
        let sessions: Vec<SessionId> =
            serde_json::from_value(control(&h, Control::Sessions).await.unwrap()).unwrap();
        let mut identity = approval("directory reader", false);
        identity.grant.session = Some(sessions[0]);
        identity.grant.expires = Some(terminal_engine_remote::device::now() + 90);
        let ticket = control(
            &h,
            Control::Invite {
                name: identity.name,
                grant: identity.grant,
                ttl: 90,
                automatic: true,
            },
        )
        .await
        .unwrap();
        control(
            &d,
            Control::Redeem {
                ticket: ticket.as_str().unwrap().into(),
                name: "shared".into(),
            },
        )
        .await
        .unwrap();
        let viewer = app(&d, &guest, "viewer", false).await;
        let cached = Control::CachedDirectory { host: id };
        let entry = viewer.directory(id).await.unwrap();
        assert_eq!(entry.sessions, [sessions[0]]);
        assert!(entry.expires <= terminal_engine_remote::device::now() + 90);
        assert_eq!(viewer.directory(id).await.unwrap().sessions, entry.sessions);
        assert!(matches!(
            viewer.call(cached.clone()).await,
            Err(Error::Denied)
        ));
        assert_eq!(
            control(&d, cached.clone()).await.unwrap()["sessions"],
            serde_json::json!(entry.sessions)
        );

        let mut scoped = approval("restricted", false);
        scoped.grant.session = Some(sessions[1]);
        control(
            &d,
            Control::SetApp {
                id: viewer.id(),
                identity: scoped,
            },
        )
        .await
        .unwrap();
        let previous = viewer.directory(id).await.unwrap();
        assert!(previous.sessions.is_empty());
        let (changed, expanded) = tokio::join!(
            viewer.watch_directory(&previous),
            control(
                &h,
                Control::SetDevice {
                    id: guest.id(),
                    identity: approval("expanded", false),
                },
            )
        );
        expanded.unwrap();
        let current = changed.unwrap();
        assert_eq!(current.sessions, [sessions[1]]);
        let (watch, revoke) = tokio::join!(
            viewer.watch_directory(&current),
            control(&d, Control::RevokeApp { id: viewer.id() })
        );
        revoke.unwrap();
        assert!(matches!(watch, Err(Error::Denied)));
        control(&h, Control::RevokeDevice { id: guest.id() })
            .await
            .unwrap();
        assert!(matches!(
            control(&d, Control::Directory { host: id }).await,
            Err(Error::Denied)
        ));
        assert!(matches!(control(&d, cached).await, Err(Error::Denied)));
        viewer.close().await;
        guest.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
        registry::rotate(&d, &base.path().join("backup")).unwrap();
        assert!(!d.join("directory.redb").exists());
    })
    .await
    .expect("directory service deadline");
}

#[cfg(feature = "directory")]
#[tokio::test]
async fn embedded_directory_wakes_on_share_and_survives_a_missed_notification() {
    use std::{process::Command, sync::Arc};
    use terminal_engine::Scheduler;
    use terminal_engine_remote::{EmbeddedHost, Host};
    use tokio::sync::Notify;

    async fn drive<T>(
        owner: &mut EmbeddedHost,
        scheduler: &mut Scheduler,
        ready: &Notify,
        work: impl Future<Output = T>,
    ) -> T {
        tokio::pin!(work);
        loop {
            tokio::select! {
                value = &mut work => return value,
                _ = ready.notified() => {
                    scheduler.service();
                    owner.pump(scheduler).unwrap();
                }
            }
        }
    }

    tokio::time::timeout(Duration::from_secs(10), async {
        let base = tempfile::tempdir().unwrap();
        let h = base.path().join("host");
        let d = base.path().join("guest");
        registry::initialize(&h).unwrap();
        let config = || Config {
            directory: true,
            ..Default::default()
        };
        let mut scheduler = Scheduler::default();
        let ready = Arc::new(Notify::new());
        let signaller = ready.clone();
        scheduler.set_waker(Some(Arc::new(move || signaller.notify_one())));
        let (source, mut owner) = Host::embedded(&scheduler);
        let host = Device::start_with_host(&h, config(), source).await.unwrap();
        let guest = start(&d, config()).await;
        let ticket = control(
            &h,
            Control::Invite {
                name: "guest".into(),
                grant: approval("", false).grant,
                ttl: 90,
                automatic: true,
            },
        )
        .await
        .unwrap();
        control(
            &d,
            Control::Redeem {
                ticket: ticket.as_str().unwrap().into(),
                name: "host".into(),
            },
        )
        .await
        .unwrap();
        let viewer = app(&d, &guest, "viewer", false).await;
        let empty = drive(
            &mut owner,
            &mut scheduler,
            &ready,
            viewer.directory(host.id()),
        )
        .await
        .unwrap();
        assert!(empty.sessions.is_empty());

        // The scheduler is empty. Only the watch's initial list request can wake it.
        let watch = viewer.watch_directory(&empty);
        tokio::pin!(watch);
        tokio::select! {
            result = &mut watch => panic!("no membership change yet: {result:?}"),
            _ = ready.notified() => {}
        }
        scheduler.service();
        owner.pump(&mut scheduler).unwrap();
        let session = scheduler
            .spawn_command(Default::default(), Command::new("/bin/cat"))
            .unwrap();
        owner.share(&mut scheduler, session).unwrap();
        let current = drive(&mut owner, &mut scheduler, &ready, watch)
            .await
            .unwrap();
        assert_eq!(current.sessions, [session]);
        assert!(owner.unshare(session));
        let changed = drive(
            &mut owner,
            &mut scheduler,
            &ready,
            viewer.watch_directory(&current),
        )
        .await
        .unwrap();
        assert!(changed.sessions.is_empty());
        viewer.close().await;
        guest.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
        assert!(scheduler.session(session).is_some());
    })
    .await
    .expect("embedded directory deadline");
}

#[tokio::test]
async fn owner_can_revoke_an_app_while_its_watches_fill_local_capacity() {
    use futures_util::{StreamExt, stream::FuturesUnordered};

    tokio::time::timeout(Duration::from_secs(12), async {
        let root = tempfile::tempdir().unwrap();
        let h = root.path().join("host");
        let d = root.path().join("guest");
        let mut config = host_config();
        // Isolate local request saturation from the host's independent stream limit.
        config.server.auxiliary_streams = 64;
        let host = start(&h, config).await;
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

/// Keep both daemons and the PTY alive across repeated application turnover.
/// Use a small round count for local acceptance and increase it for an unattended soak.
#[tokio::test]
#[ignore = "opt-in device soak"]
async fn device_soak() {
    let rounds = std::env::var("TERMINAL_ENGINE_SOAK_ROUNDS")
        .map(|value| value.parse::<u32>().expect("positive number of rounds"))
        .unwrap_or(1000);
    assert!(rounds > 0);
    let base = tempfile::tempdir().unwrap();
    let h = base.path().join("host");
    let d = base.path().join("client");
    let host = start(&h, host_config()).await;
    let device = start(&d, Config::default()).await;
    let token = control(
        &h,
        Control::Invite {
            name: "device".into(),
            grant: approval("", true).grant,
            ttl: 90,
            automatic: true,
        },
    )
    .await
    .unwrap();
    let answer = control(
        &d,
        Control::Redeem {
            ticket: token.as_str().unwrap().into(),
            name: "host".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(answer["approved"], true);
    let id = host.id();
    let observer = app(&d, &device, "observer", false).await;
    let session = observer.sessions(id).await.unwrap()[0];
    let mut replica = Replica::new();
    observer.sync(id, session, &mut replica).await.unwrap();
    for round in 0..rounds {
        tokio::time::timeout(Duration::from_secs(10), async {
            let writer = app(&d, &device, "writer", true).await;
            writer.claim(id, session).await.unwrap();
            let marker = format!("device-round-{round}.");
            let key = Uuid::new_v4();
            let result = writer
                .input(id, session, key, format!("{marker}\n").into_bytes())
                .await
                .unwrap();
            assert!(matches!(result, InputStatus::Accepted { .. }));
            while !replica
                .session()
                .unwrap()
                .screen_text()
                .unwrap()
                .contains(&marker)
            {
                observer.watch(id, session, &mut replica).await.unwrap();
            }
            assert!(matches!(
                writer.receipt(id, session, key).await.unwrap(),
                InputStatus::Accepted { .. }
            ));
            control(&d, Control::RevokeApp { id: writer.id() })
                .await
                .unwrap();
            assert!(writer.claim(id, session).await.is_err());
            writer.close().await;
        })
        .await
        .unwrap_or_else(|_| panic!("device soak stalled at round {round}"));
    }
    let state = control(&d, Control::Status).await.unwrap();
    assert_eq!(state["apps"].as_object().unwrap().len(), 1);
    observer.close().await;
    device.shutdown().await.unwrap();
    host.shutdown().await.unwrap();
}

#[test]
fn state_lock_rejects_shared_linked_and_nonregular_files() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };
    use terminal_engine_remote::device::lock;

    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("device");
    let path = root.path().join("device.lock");
    let guard = lock(&dir).unwrap();
    assert!(matches!(lock(&dir), Err(Error::Busy)));
    drop(guard);
    let linked = root.path().join("linked-lock");
    fs::hard_link(&path, &linked).unwrap();
    assert!(matches!(lock(&dir), Err(Error::Invalid(_))));
    fs::remove_file(&linked).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(matches!(lock(&dir), Err(Error::Invalid(_))));
    fs::remove_file(&path).unwrap();
    symlink(&linked, &path).unwrap();
    assert!(lock(&dir).is_err());
    fs::remove_file(&path).unwrap();
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        &path,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .unwrap();
    assert!(matches!(lock(&dir), Err(Error::Invalid(_))));
}

#[tokio::test]
async fn local_semantic_grants_subscriptions_and_revocation_cross_the_broker() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let base = tempfile::tempdir().unwrap();
        let h = base.path().join("host");
        let d = base.path().join("client");
        let host = start(&h, host_config()).await;
        let device = start(&d, Config::default()).await;
        let mut identity = approval("full device", true);
        identity.grant.access = Access::ALL;
        control(
            &h,
            Control::SetDevice {
                id: device.id(),
                identity: identity.clone(),
            },
        )
        .await
        .unwrap();
        let status = control(&h, Control::Status).await.unwrap();
        let addr = serde_json::from_value(status["address"].clone()).unwrap();
        control(
            &d,
            Control::Remember {
                id: host.id(),
                contact: terminal_engine_remote::device::Contact {
                    name: "host".into(),
                    addr,
                },
            },
        )
        .await
        .unwrap();
        let writer = app(&d, &device, "writer", true).await;
        let observer = app(&d, &device, "observer", false).await;
        let session = writer.sessions(host.id()).await.unwrap()[0];
        // The remote device has history permission. A local app must still opt in,
        // whether its grant is broad or restricted to one session.
        for scope in [None, Some(session)] {
            let mut restricted = approval("no local history", false);
            restricted.grant.session = scope;
            control(
                &d,
                Control::SetApp {
                    id: observer.id(),
                    identity: restricted,
                },
            )
            .await
            .unwrap();
            for request in [Request::Semantic, Request::SemanticWatch { since: None }] {
                assert!(matches!(
                    observer
                        .call(Control::Remote {
                            host: host.id(),
                            session: Some(session),
                            request,
                        })
                        .await,
                    Err(Error::Denied)
                ));
            }
        }
        identity.name = "local history".into();
        identity.grant.access.write = false;
        control(
            &d,
            Control::SetApp {
                id: observer.id(),
                identity: identity,
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            observer.remote(host.id(), Some(session), Request::Semantic).await.unwrap(),
            Response::Semantic { session: id, .. } if id == session
        ));
        writer.claim(host.id(), session).await.unwrap();
        let Response::SemanticUpdate(initial) = observer
            .remote(
                host.id(),
                Some(session),
                Request::SemanticWatch { since: None },
            )
            .await
            .unwrap()
        else {
            panic!("expected semantic initial state")
        };
        {
            let watch = observer.remote(
                host.id(),
                Some(session),
                Request::SemanticWatch {
                    since: Some(initial.cursor),
                },
            );
            tokio::pin!(watch);
            // An idle semantic subscription must not hold the shared command lock.
            tokio::select! {
                biased;
                result = &mut watch => panic!("idle semantic watch completed: {result:?}"),
                result = writer.receipt(host.id(), session, Uuid::new_v4()) => {
                    assert!(matches!(result.unwrap(), InputStatus::Unknown));
                }
            }
            // Cancelling this app's watch must preserve the other app's writer.
        }
        writer.resize(host.id(), session, 91, 24).await.unwrap();
        let Response::SemanticUpdate(initial) = observer
            .remote(
                host.id(),
                Some(session),
                Request::SemanticWatch { since: None },
            )
            .await
            .unwrap()
        else {
            panic!("expected current semantic state")
        };
        {
            let watch = observer.remote(
                host.id(),
                Some(session),
                Request::SemanticWatch {
                    since: Some(initial.cursor),
                },
            );
            tokio::pin!(watch);
            tokio::select! {
                biased;
                result = &mut watch => panic!("idle semantic watch completed: {result:?}"),
                result = writer.receipt(host.id(), session, Uuid::new_v4()) => {
                    assert!(matches!(result.unwrap(), InputStatus::Unknown));
                }
            }
            let (result, revoked) =
                tokio::join!(watch, control(&d, Control::RevokeApp { id: observer.id() }));
            revoked.unwrap();
            assert!(matches!(result, Err(Error::Denied)));
        }
        writer.resize(host.id(), session, 92, 24).await.unwrap();
        writer.release(host.id(), session).await.unwrap();
        observer.close().await;
        writer.close().await;
        device.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
    })
    .await
    .expect("local semantic authorization and revocation deadline");
}

#[tokio::test]
async fn coordinated_device_reports_track_consent_presence_and_revocation() {
    use terminal_engine_remote::{
        EndpointAddr,
        device::{Contact, EnrollmentState},
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        let root = tempfile::tempdir().unwrap();
        let h = root.path().join("host");
        let d = root.path().join("client");
        let host = start(&h, Config::default()).await;
        let device = start(&d, Config::default()).await;
        let owner = DeviceClient::new(
            host.local_addr().clone(),
            terminal_engine_remote::read_key(&h.join("owner.key")).unwrap(),
        )
        .await
        .unwrap();
        let application = app(&d, &device, "observer", false).await;
        assert!(matches!(
            application.device_report().await,
            Err(Error::Denied)
        ));
        let initial = owner.device_report().await.unwrap();
        assert!(matches!(
            application.watch_device_report(&initial).await,
            Err(Error::Denied)
        ));
        let ticket = control(
            &h,
            Control::Invite {
                name: "peer".into(),
                grant: approval("", false).grant,
                ttl: 60,
                automatic: false,
            },
        )
        .await
        .unwrap();
        control(
            &d,
            Control::Redeem {
                ticket: ticket.as_str().unwrap().into(),
                name: "host".into(),
            },
        )
        .await
        .unwrap();
        // A change before subscription must not require caller polling.
        let pending = owner.watch_device_report(&initial).await.unwrap();
        assert!(matches!(
            pending.enrollment[&device.id()],
            EnrollmentState::Pending(_)
        ));
        assert!(pending.presence.is_empty());
        let (approved, changed) = tokio::join!(
            owner.watch_device_report(&pending),
            control(&h, Control::Approve { id: device.id() }),
        );
        changed.unwrap();
        let approved = approved.unwrap();
        assert!(matches!(
            approved.enrollment[&device.id()],
            EnrollmentState::Approved(_)
        ));
        assert!(application.sessions(host.id()).await.unwrap().is_empty());
        let present = owner.watch_device_report(&approved).await.unwrap();
        assert_eq!(present.presence.len(), 1);
        assert_eq!(present.presence[0].peer, device.id());
        let (revoked, changed) = tokio::join!(
            owner.watch_device_report(&present),
            control(&h, Control::RevokeDevice { id: device.id() }),
        );
        changed.unwrap();
        let revoked = revoked.unwrap();
        assert!(matches!(
            revoked.enrollment[&device.id()],
            EnrollmentState::Revoked
        ));
        assert!(revoked.presence.is_empty());
        assert!(application.sessions(host.id()).await.is_err());
        let address = EndpointAddr::from(device.id());
        control(
            &h,
            Control::Remember {
                id: device.id(),
                contact: Contact {
                    name: "private route".into(),
                    addr: address.clone(),
                },
            },
        )
        .await
        .unwrap();
        let remembered = owner.watch_device_report(&revoked).await.unwrap();
        assert_eq!(remembered.discovered, vec![address]);
        assert!(remembered.presence.is_empty());
        assert!(matches!(
            remembered.enrollment[&device.id()],
            EnrollmentState::Revoked
        ));
        application.close().await;
        owner.close().await;
        device.shutdown().await.unwrap();
        host.shutdown().await.unwrap();
    })
    .await
    .expect("coordinated device reporting deadline");
}
