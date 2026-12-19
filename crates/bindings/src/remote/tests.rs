use super::*;
use std::{collections::HashMap, process::Command, sync::mpsc, thread, time::Instant};
use terminal_engine_remote::{Access, Host, Launch, Server};

#[test]
fn remote_control_observation_and_owner_shutdown() {
    // The foreign-style blocking API must also work when called inside a runtime.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "stty -echo; printf ready; while IFS= read -r line; do printf 'seen:%s\\n' \"$line\"; done",
        ]);
        let host = Host::new(vec![Launch {
            command,
            options: Default::default(),
            history: None,
        }])
        .unwrap();
        let key = SecretKey::generate();
        let peer = key.public();
        let server = Server::bind(
            Network::direct(SecretKey::generate()),
            host,
            HashMap::from([(peer, Access::ALL)]),
            None,
        )
        .await
        .unwrap();
        let address = server.addr();
        let client = RemoteClient::connect(RemoteOptions {
            secret_key: key.to_bytes().to_vec(),
            host_id: address.id.to_string(),
            direct_addresses: address.ip_addrs().map(ToString::to_string).collect(),
            relay_url: None,
        })
        .unwrap();
        assert_eq!(client.id(), peer.to_string());
        let sessions = client.list_sessions().unwrap();
        let session = sessions.into_iter().next().unwrap();
        client.attach(session.clone()).unwrap();
        let initial = wait_for_text(&client, "ready");
        assert_eq!(initial.observation.session_id, session);
        assert_eq!(initial.cursor.session_id, session);
        assert!(initial.observation.alive);

        let manifest = client.export_artifact(crate::ArtifactKind::Checkpoint).unwrap();
        let retained = crate::ArtifactManifest::from_json(manifest.to_json().unwrap()).unwrap();
        assert_eq!(retained.session_id(), session);
        assert!(client.artifact_range(retained.clone(), 1).is_err());
        let destination = tempfile::NamedTempFile::new().unwrap();
        client.download_artifact(retained.clone(), destination.path().to_str().unwrap().into()).unwrap();
        retained.native.verify(&std::fs::read(destination.path()).unwrap()).unwrap();

        // Attaching must not silently acquire control.
        assert!(client.send(remote_input_id(), b"forbidden\n".to_vec()).is_err());
        client.claim().unwrap();
        let input_id = remote_input_id();
        assert!(matches!(
            client.send(input_id.clone(), b"remote-ok\n".to_vec()).unwrap(),
            RemoteInputStatus::Accepted { .. }
        ));
        let observed = wait_for_text(&client, "seen:remote-ok");
        assert!(observed.cursor.sequence >= initial.cursor.sequence);
        assert!(matches!(
            client.receipt(input_id).unwrap(),
            RemoteInputStatus::Accepted { .. }
        ));
        let diagnostics_text = client.diagnostics_json().unwrap();
        let diagnostics: serde_json::Value = serde_json::from_str(&diagnostics_text).unwrap();
        assert_eq!(diagnostics["connection"]["commands"]["attached"], true);
        assert_eq!(diagnostics["connection"]["commands"]["writer"], "claimed");
        assert_eq!(diagnostics["replica"]["scope"], "local_replica");
        for private in ["remote-ok", &session, &peer.to_string()] {
            assert!(!diagnostics_text.contains(private));
        }
        client.resize(91, 29).unwrap();
        let resized = client.observe().unwrap();
        assert_eq!((resized.observation.columns, resized.observation.rows), (91, 29));

        // A parked watch cannot own the replica while another API reads or reattaches.
        let watcher = idle_watch(&client);
        let concurrent = client.clone();
        let attached = session.clone();
        let (done, result) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || {
            let observation = concurrent.observe()?;
            concurrent.attach(attached)?;
            done.send(observation).unwrap();
            Ok::<_, RemoteError>(())
        });
        let observed = result.recv_timeout(Duration::from_secs(2));
        if observed.is_err() {
            client.shutdown().unwrap();
        }
        assert!(observed.unwrap().cursor.sequence >= resized.cursor.sequence);
        reader.join().unwrap().unwrap();
        assert!(watcher.join().unwrap().is_err());
        assert_eq!(client.observe().unwrap().cursor.session_id, session);

        client.reconnect().unwrap();
        assert!(client.send(remote_input_id(), b"no-lease\n".to_vec()).is_err());
        client.claim().unwrap();
        client.send(remote_input_id(), b"still-connected".to_vec()).unwrap();
        client.key(remote_input_id(), KeyInput {
            action: KeyAction::Press,
            physical_key: PhysicalKey::Enter,
            modifiers: 0,
            consumed_modifiers: 0,
            unshifted_codepoint: None,
            text: String::new(),
            composing: false,
        }).unwrap();
        wait_for_text(&client, "seen:still-connected");

        let watcher = idle_watch(&client);
        let shutdown = Instant::now();
        client.shutdown().unwrap();
        assert!(matches!(watcher.join().unwrap(), Err(RemoteError::Closed)));
        assert!(shutdown.elapsed() < Duration::from_secs(2));
        assert!(matches!(client.observe(), Err(RemoteError::Closed)));
        client.shutdown().unwrap();
        drop(client);
        server.shutdown().await;
    });
}

fn wait_for_text(client: &RemoteClient, text: &str) -> RemoteObservation {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut observation = client.observe().unwrap();
    while !observation.observation.text.contains(text) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "remote output did not contain {text:?}"
        );
        observation = client.watch(remaining.as_millis().max(1) as u32).unwrap();
    }
    observation
}

fn idle_watch(client: &Arc<RemoteClient>) -> thread::JoinHandle<Result<RemoteObservation>> {
    let (started, waiting) = mpsc::sync_channel(1);
    client
        .owner
        .run(move |state| async move {
            *state.1.waiting.borrow_mut() = Some(started);
            Ok(())
        })
        .unwrap();
    let client = client.clone();
    let watcher = thread::spawn(move || client.watch(10_000));
    waiting.recv_timeout(Duration::from_secs(2)).unwrap();
    watcher
}

#[test]
fn invalid_key_fails_before_starting_a_runtime() {
    let result = RemoteClient::connect(RemoteOptions {
        secret_key: vec![0; 31],
        host_id: String::new(),
        direct_addresses: Vec::new(),
        relay_url: None,
    });
    assert!(matches!(result, Err(RemoteError::Invalid { .. })));
}

#[test]
fn remote_errors_keep_actionable_categories_and_uncertainty() {
    use terminal_engine::persistence::{Error as PersistenceError, ErrorKind};
    use terminal_engine_remote::Error;
    assert!(matches!(remote(Error::Denied), RemoteError::Denied));
    assert!(matches!(remote(Error::Busy), RemoteError::Busy));
    assert!(matches!(remote(Error::WriterOwned), RemoteError::Busy));
    assert!(matches!(
        remote(Error::Invalid("access denied".into())),
        RemoteError::Invalid { detail } if detail == "access denied"
    ));
    assert!(matches!(
        remote(PersistenceError {
            kind: ErrorKind::Integrity,
            message: "checkpoint mismatch".into(),
        }.into()),
        RemoteError::Persistence { category: PersistenceErrorCategory::Integrity, detail }
            if detail == "checkpoint mismatch"
    ));
    assert!(matches!(
        remote(Error::Uncertain("query the receipt".into())),
        RemoteError::Uncertain { .. }
    ));
    assert!(matches!(
        remote(Error::Remote("access denied".into())),
        RemoteError::Failed { .. }
    ));
}
