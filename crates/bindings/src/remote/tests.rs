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
        client.resize(91, 29).unwrap();
        let resized = client.observe().unwrap();
        assert_eq!((resized.observation.columns, resized.observation.rows), (91, 29));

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

        let watching = client.clone();
        let (started, waiting) = mpsc::sync_channel(1);
        let watcher = thread::spawn(move || {
            started.send(()).unwrap();
            loop {
                match watching.watch(10_000) {
                    Ok(_) => continue,
                    Err(RemoteError::Closed) => break,
                    Err(error) => panic!("watch failed: {error}"),
                }
            }
        });
        waiting.recv().unwrap();
        let shutdown = Instant::now();
        client.shutdown().unwrap();
        watcher.join().unwrap();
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
