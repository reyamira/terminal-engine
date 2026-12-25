#![cfg(unix)]

use nix::{
    errno::Errno,
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

// Stops a stuck test. It is long because a busy machine can be slow, and a passing test never waits for it.
const DEADLINE: Duration = Duration::from_secs(60);

struct Process {
    child: Option<Child>,
    input: Option<ChildStdin>,
    output: mpsc::Receiver<Value>,
}

impl Process {
    fn start(arguments: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_terminal-engine-operations"))
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let value = serde_json::from_str(&line).expect("JSON-only process output");
                if sender.send(value).is_err() {
                    break;
                }
            }
        });
        Self {
            child: Some(child),
            input,
            output,
        }
    }

    fn read(&self) -> Value {
        self.output
            .recv_timeout(DEADLINE)
            .expect("bounded process response")
    }

    fn line(&mut self, line: impl std::fmt::Display) {
        writeln!(self.input.as_mut().unwrap(), "{line}").unwrap();
        self.input.as_mut().unwrap().flush().unwrap();
    }

    fn finish(&mut self, signal: bool) {
        drop(self.input.take());
        let Some(mut child) = self.child.take() else {
            return;
        };
        let pid = Pid::from_raw(child.id() as i32);
        if signal {
            kill(pid, Signal::SIGTERM).unwrap();
        }
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(child.wait());
        });
        match receiver.recv_timeout(DEADLINE) {
            Ok(result) => assert!(result.unwrap().success()),
            Err(error) => {
                let _ = kill(pid, Signal::SIGKILL);
                let _ = receiver.recv_timeout(DEADLINE);
                panic!("process did not stop: {error}");
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
            // Teardown normally uses finish(), which checks the shutdown deadline and exit status.
            let _ = child.wait();
        }
    }
}

struct Host {
    process: Process,
    socket: PathBuf,
    _directory: tempfile::TempDir,
}

impl Host {
    fn start(permissions: &[&str]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.path().canonicalize().unwrap().join("host.sock");
        let mut arguments = permissions.to_vec();
        arguments.extend(["serve", "--socket", socket.to_str().unwrap()]);
        let process = Process::start(&arguments);
        assert_eq!(process.read()["ready"], true);
        assert_eq!(
            fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
            0o600
        );
        Self {
            process,
            socket,
            _directory: directory,
        }
    }

    fn stop(&mut self) {
        self.process.finish(true);
        assert!(!self.socket.exists(), "shutdown must remove its socket");
    }
}

struct Connection(BufReader<UnixStream>);

impl Connection {
    fn new(path: &Path) -> Self {
        let stream = UnixStream::connect(path).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        Self(BufReader::new(stream))
    }

    fn send(&mut self, tool: &str, arguments: Value) {
        writeln!(
            self.0.get_mut(),
            "{}",
            json!({"tool":tool,"arguments":arguments})
        )
        .unwrap();
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        assert!(self.0.read_line(&mut line).unwrap() > 0);
        serde_json::from_str(&line).unwrap()
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.send(tool, arguments);
        let value = self.read();
        assert_eq!(value["ok"], true, "{value}");
        value["result"].clone()
    }

    fn denied(&mut self, tool: &str, arguments: Value, code: &str) {
        self.send(tool, arguments);
        let value = self.read();
        assert_eq!(value["ok"], false, "{value}");
        assert_eq!(value["error"]["code"], code, "{value}");
    }

    fn disconnect(mut self) {
        self.0.get_mut().shutdown(Shutdown::Write).unwrap();
        let mut rest = Vec::new();
        self.0.read_to_end(&mut rest).unwrap();
        // Host EOF follows lease release, including cancellation of an in-flight wait.
    }
}

fn child_gone(snapshot: &Value) {
    let pid = Pid::from_raw(snapshot["session"]["pid"].as_i64().unwrap() as i32);
    assert_eq!(
        kill(pid, None),
        Err(Errno::ESRCH),
        "the host must reap its child"
    );
}

#[test]
fn multiple_readers_explicit_handoff_disconnect_and_shutdown() {
    let mut host = Host::start(&["--allow-control"]);
    let mut first = Connection::new(&host.socket);
    let spawned = first.call("spawn", json!({"executable":"/bin/sh","args":["-c","read value; printf 'shared:%s\\n' \"$value\"; read hold"]}));
    let id = spawned["session"]["id"].clone();
    assert!(id.as_str().unwrap().len() > 20);
    first.denied("send", json!({"text":"blocked\n"}), "input_required");
    first.call("claim", json!({}));
    let mut second = Connection::new(&host.socket);
    let mut waiting = Connection::new(&host.socket);
    for reader in [&mut second, &mut waiting] {
        assert_eq!(
            reader.call("attach", json!({"session":id}))["session"]["id"],
            id
        );
    }
    second.denied("claim", json!({}), "input_owned");
    second.denied("resize", json!({"columns":90,"rows":30}), "input_required");
    second.denied("terminate", json!({}), "input_required");
    let captured = second.call(
        "capture",
        json!({"condition":{"geometry":{"columns":80,"rows":24}},"timeout_ms":60000}),
    );
    assert_eq!(captured["status"], "matched");
    assert_eq!(captured["snapshot"]["session"]["id"], id);
    assert_eq!(captured["evidence"]["condition_matched"], true);
    assert_eq!(captured["evidence"]["output_barrier_reached"], true);
    assert_eq!(captured["evidence"]["input_delivery"], Value::Null);
    second.denied(
        "capture",
        json!({"session":"another-session","condition":"prompt"}),
        "not_attached",
    );
    waiting.send(
        "wait",
        json!({"condition":{"visible_text":"never-matches"},"timeout_ms":60000}),
    );
    second.send(
        "wait",
        json!({"condition":{"visible_text":"shared:ready"},"timeout_ms":60000}),
    );
    first.call("send", json!({"text":"ready\n"}));
    let matched = second.read();
    assert_eq!(matched["ok"], true, "{matched}");
    assert!(
        matched["result"]["visible_text"]
            .as_str()
            .unwrap()
            .contains("shared:ready")
    );
    first.call("release", json!({}));
    second.call("claim", json!({}));
    first.denied("send", json!({"text":"blocked\n"}), "input_required");
    assert_eq!(
        second.call("resize", json!({"columns":91,"rows":31}))["session"]["columns"],
        91
    );
    waiting.disconnect();
    second.disconnect();
    // A disconnected owner releases its lease without terminating the session.
    first.call("claim", json!({}));
    first.call("detach", json!({}));
    first.denied("observe", json!({}), "not_attached");
    first.disconnect();
    let mut reconnected = Connection::new(&host.socket);
    let listed = reconnected.call("list", json!({}));
    assert_eq!(listed["sessions"][0]["session"]["id"], id);
    assert_eq!(listed["sessions"][0]["input_owned"], false);
    assert_eq!(
        reconnected.call("attach", json!({"session":id}))["session"]["rows"],
        31
    );
    host.stop();
    child_gone(&spawned);
    let mut remaining = String::new();
    assert_eq!(reconnected.0.read_line(&mut remaining).unwrap(), 0);
}

#[test]
fn host_permissions_apply_after_a_client_claims_input() {
    let mut host = Host::start(&["--allow", "spawn"]);
    let mut connection = Connection::new(&host.socket);
    let spawned = connection.call(
        "spawn",
        json!({"executable":"/bin/sh","args":["-c","read hold"]}),
    );
    connection.call("claim", json!({}));
    for (tool, arguments) in [
        ("send", json!({"text":"no\n"})),
        ("resize", json!({"columns":90,"rows":30})),
        ("terminate", json!({})),
    ] {
        connection.denied(tool, arguments, "permission_denied");
    }
    connection.call("observe", json!({}));
    host.stop();
    child_gone(&spawned);
    let mut read_only = Host::start(&[]);
    Connection::new(&read_only.socket).denied(
        "spawn",
        json!({"executable":"/bin/sh"}),
        "permission_denied",
    );
    read_only.stop();
}

#[test]
fn cli_connection_modes_preserve_sessions_and_use_cli_projection() {
    let mut host = Host::start(&["--allow-control"]);
    let path = host.socket.to_str().unwrap();
    let mut batch = Process::start(&["connect", "--socket", path, "batch"]);
    batch.line(
        json!({"tool":"spawn","arguments":{"executable":"/bin/sh","args":["-c","read hold"]}}),
    );
    let spawned = batch.read();
    assert_eq!(spawned["ok"], true, "{spawned}");
    let id = spawned["result"]["session"]["id"].as_str().unwrap();
    batch.finish(false);
    let mut repl = Process::start(&["connect", "--socket", path, "repl"]);
    repl.line(format!("attach --session {id}"));
    assert_eq!(repl.read()["result"]["session"]["id"], id);
    repl.line("claim");
    assert_eq!(repl.read()["result"]["input_owner"], true);
    repl.line("release");
    assert_eq!(repl.read()["result"]["input_owner"], false);
    repl.line("quit");
    repl.finish(false);
    let mut one = Process::start(&[
        "connect",
        "--socket",
        path,
        "--attach",
        id,
        "--input",
        "resize",
        "--columns",
        "94",
        "--rows",
        "34",
    ]);
    assert_eq!(one.read()["result"]["session"]["columns"], 94);
    one.finish(false);
    let mut cleanup = Connection::new(&host.socket);
    cleanup.call("attach", json!({"session":id}));
    cleanup.call("claim", json!({}));
    cleanup.call("terminate", json!({}));
    assert_eq!(cleanup.call("list", json!({}))["sessions"], json!([]));
    child_gone(&spawned["result"]);
    host.stop();
}

#[test]
fn socket_paths_are_private_and_never_overwrite_existing_entries() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path().canonicalize().unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let existing = directory.join("existing");
    fs::write(&existing, "preserve").unwrap();
    let alias = directory.join("alias");
    symlink(&directory, &alias).unwrap();
    let public = directory.join("public");
    fs::create_dir(&public).unwrap();
    fs::set_permissions(&public, fs::Permissions::from_mode(0o755)).unwrap();
    for path in [
        existing.clone(),
        alias.join("host.sock"),
        public.join("host.sock"),
        PathBuf::from("relative.sock"),
    ] {
        let status = Command::new(env!("CARGO_BIN_EXE_terminal-engine-operations"))
            .args(["serve", "--socket", path.to_str().unwrap()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "must reject {}", path.display());
    }
    assert_eq!(fs::read_to_string(existing).unwrap(), "preserve");
    assert!(!directory.join("host.sock").exists());
    let mut host = Host::start(&[]);
    let status = Command::new(env!("CARGO_BIN_EXE_terminal-engine-operations"))
        .args(["serve", "--socket", host.socket.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    Connection::new(&host.socket).call("list", json!({}));
    host.stop();
}

#[test]
fn cli_cancellation_preserves_accepted_interaction_receipt() {
    let mut host = Host::start(&["--allow-control"]);
    let mut observer = Connection::new(&host.socket);
    let spawned = observer.call(
        "spawn",
        json!({
            "executable":"/bin/sh","args":["-c","read value; printf accepted-input; read hold"]
        }),
    );
    let id = spawned["session"]["id"].as_str().unwrap();
    let mut client = Process::start(&[
        "connect",
        "--socket",
        host.socket.to_str().unwrap(),
        "--attach",
        id,
        "--input",
        "interact",
        "--actions",
        "[{\"kind\":\"send\",\"text\":\"payload\\n\"},{\"kind\":\"expect\",\"condition\":{\"visible_text\":\"never-produced\"}}]",
    ]);
    observer.call(
        "wait",
        json!({"condition":{"visible_text":"accepted-input"},"timeout_ms":60000}),
    );
    kill(
        Pid::from_raw(client.child.as_ref().unwrap().id() as i32),
        Signal::SIGINT,
    )
    .unwrap();
    let response = client.read();
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(response["result"]["failure"]["code"], "cancelled");
    assert_eq!(response["result"]["receipts"][0]["session_id"], id);
    observer.call(
        "delivery",
        json!({"receipt":response["result"]["receipts"][0]}),
    );
    client.finish(false);
    host.stop();
    child_gone(&spawned);
}

fn apply_sync(state: &mut Value, sync: &Value) {
    match sync["kind"].as_str().unwrap() {
        "full" => *state = sync["state"].clone(),
        "updates" => {
            for update in sync["updates"].as_array().unwrap() {
                if let Some(removed) = update["delta"]["remove"].as_array() {
                    for key in removed {
                        state.as_object_mut().unwrap().remove(key.as_str().unwrap());
                    }
                }
                for (field, value) in update["delta"]["set"].as_object().unwrap() {
                    state[field] = value.clone();
                }
            }
        }
        kind => panic!("unknown sync kind: {kind}"),
    }
}

#[test]
fn reconnect_sync_replays_changes_without_restoring_input_and_resyncs_gaps() {
    let mut host = Host::start(&["--allow-control"]);
    let mut writer = Connection::new(&host.socket);
    let spawned = writer.call(
        "spawn",
        json!({"executable":"/bin/sh","args":["-c","read hold"]}),
    );
    let id = spawned["session"]["id"].clone();
    let initial = writer.call("sync", json!({}));
    assert_eq!(initial["kind"], "full");
    let mut state = initial["state"].clone();
    let initial_cursor = initial["cursor"].clone();
    writer.call("claim", json!({}));
    writer.call("resize", json!({"columns":93,"rows":32}));
    writer.disconnect();

    let mut reader = Connection::new(&host.socket);
    reader.call("attach", json!({"session":id}));
    let updates = reader.call("sync", json!({"cursor":initial_cursor}));
    assert_eq!(updates["kind"], "updates", "{updates}");
    assert!(updates.get("state").is_none());
    apply_sync(&mut state, &updates);
    assert_eq!(state["session"]["columns"], 93);
    assert_eq!(state["session"]["rows"], 32);
    reader.denied("send", json!({"text":"not-owned\n"}), "input_required");
    reader.denied(
        "sync",
        json!({"cursor":updates["cursor"],"input_owner":true}),
        "invalid_input",
    );
    reader.call("claim", json!({}));
    for index in 0..65 {
        reader.call("resize", json!({"columns":94 + index,"rows":32}));
    }
    let full = reader.call("sync", json!({"cursor":initial_cursor}));
    assert_eq!(full["kind"], "full");
    apply_sync(&mut state, &full);
    assert_eq!(state["session"]["columns"], 158);
    let current = reader.call("sync", json!({"cursor":full["cursor"]}));
    assert_eq!(current["kind"], "updates");
    assert_eq!(current["updates"], json!([]));

    let mut direct = Process::start(&[
        "connect",
        "--socket",
        host.socket.to_str().unwrap(),
        "--attach",
        id.as_str().unwrap(),
        "sync",
        "--cursor",
        &full["cursor"].to_string(),
    ]);
    assert_eq!(direct.read()["result"]["kind"], "updates");
    direct.finish(false);
    host.stop();
    child_gone(&spawned);

    let mut restarted = Host::start(&["--allow-control"]);
    let mut fresh = Connection::new(&restarted.socket);
    let spawned = fresh.call(
        "spawn",
        json!({"executable":"/bin/sh","args":["-c","read hold"]}),
    );
    let resynced = fresh.call("sync", json!({"cursor":full["cursor"]}));
    assert_eq!(resynced["kind"], "full");
    assert_eq!(resynced["state"]["session"]["id"], spawned["session"]["id"]);
    fresh.denied("send", json!({"text":"no-lease\n"}), "input_required");
    restarted.stop();
    child_gone(&spawned);
}

#[test]
fn client_admission_is_bounded_and_disconnect_releases_a_slot() {
    let mut host = Host::start(&[]);
    let mut clients = Vec::new();
    for _ in 0..64 {
        let mut client = Connection::new(&host.socket);
        assert_eq!(client.call("list", json!({}))["sessions"], json!([]));
        clients.push(client);
    }
    let mut rejected = Connection::new(&host.socket);
    let mut line = String::new();
    assert_eq!(rejected.0.read_line(&mut line).unwrap(), 0);
    clients.pop().unwrap().disconnect();
    let mut replacement = Connection::new(&host.socket);
    assert_eq!(replacement.call("list", json!({}))["sessions"], json!([]));
    host.stop();
}

#[test]
fn document_capture_requires_connection_lease_and_explicit_consent() {
    let mut host = Host::start(&["--allow-control"]);
    let mut writer = Connection::new(&host.socket);
    let snapshot = writer.call("spawn", json!({"executable":"/bin/sh","args":["-c","read value; printf '\\033]133;C\\007public-output\\033]133;D;0\\007'; read hold"]}));
    let mut reader = Connection::new(&host.socket);
    reader.call("attach", json!({"session":snapshot["session"]["id"]}));
    reader.denied("document_history", json!({}), "document_disabled");
    let mut consent =
        json!({"capture_consent":true,"max_commands":4,"max_bytes":4096,"max_output_bytes":1024});
    reader.denied("document_start", consent.clone(), "input_required");
    writer.call("claim", json!({}));
    consent["capture_consent"] = json!(false);
    writer.denied("document_start", consent.clone(), "consent_required");
    consent["capture_consent"] = json!(true);
    writer.call("document_start", consent);
    writer.call("send", json!({"text":"ready\n"}));
    reader.call("wait", json!({"condition":{"command_completed":{"after_revision":0,"exit_code":0}},"timeout_ms":60000}));
    let history = reader.call("document_history", json!({"limit":1}));
    assert_eq!(history["commands"][0]["output"]["value"], "public-output");
    assert!(history["commands"][0].get("screen").is_none());
    let page = reader.call(
        "document_page",
        json!({"limit":1,"query":{"exit":"success"}}),
    );
    assert_eq!(page["commands"][0]["output"]["value"], "public-output");
    let safe = reader.call("document_export", json!({"max_bytes":4096}));
    assert!(
        !safe["document_json"]
            .as_str()
            .unwrap()
            .contains("public-output")
    );
    let disclosed = reader.call("document_export", json!({"max_bytes":4096,"output":true}));
    assert!(
        disclosed["document_json"]
            .as_str()
            .unwrap()
            .contains("public-output")
    );
    assert_eq!(
        reader.call("document_search", json!({"literal":"output"}))["matches"][0]["range"],
        json!({"start":7,"end":13})
    );
    reader.denied("document_clear", json!({}), "input_required");
    writer.call("document_stop", json!({}));
    assert_eq!(
        reader.call("document_history", json!({}))["capturing"],
        false
    );
    writer.call("document_clear", json!({}));
    reader.denied("document_history", json!({}), "document_disabled");
    writer.call("terminate", json!({}));
    host.stop();
}

#[test]
fn socket_cli_discovers_drift_without_unpinning_mutations() {
    use std::os::unix::net::UnixListener;
    use terminal_engine_operations::persistent::contract::{SocketContract, surface};

    fn exchange(arguments: &[&str], input: &[Value], expected: Vec<(Value, Value)>) -> Vec<Value> {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.path().canonicalize().unwrap().join("peer.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        let peer = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(DEADLINE)).unwrap();
            stream.set_write_timeout(Some(DEADLINE)).unwrap();
            let mut reader = BufReader::new(stream);
            for (request, response) in expected {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), request);
                writeln!(reader.get_mut(), "{response}").unwrap();
            }
            let mut line = String::new();
            assert_eq!(reader.read_line(&mut line).unwrap(), 0, "{line}");
        });
        let mut options = vec!["connect", "--socket", socket.to_str().unwrap()];
        options.extend_from_slice(arguments);
        let mut process = Process::start(&options);
        for call in input {
            process.line(call);
        }
        let output = (0..input.len().max(1)).map(|_| process.read()).collect();
        process.finish(false);
        peer.join().unwrap();
        output
    }

    let identity = serde_json::to_value(SocketContract::registry().identity(surface())).unwrap();
    let mut manifest =
        serde_json::to_value(SocketContract::registry().manifest(surface())).unwrap();
    manifest["fingerprint"] = json!("peer-version");
    let discovery = json!({"tool":"manifest","arguments":{}});
    let discovered = json!({"ok":true,"result":manifest});
    let mismatch = json!({"ok":false,"error":{
        "code":"contract_mismatch","message":"The operation contract does not match."
    }});
    assert_eq!(
        exchange(
            &["manifest"],
            &[],
            vec![(discovery.clone(), discovered.clone())],
        ),
        vec![discovered.clone()]
    );
    assert_eq!(
        exchange(
            &["batch"],
            &[discovery.clone(), json!({"tool":"claim"})],
            vec![
                (discovery.clone(), discovered.clone()),
                (
                    json!({"tool":"claim","arguments":{},"contract":identity}),
                    mismatch.clone(),
                ),
            ],
        ),
        vec![discovered.clone(), mismatch.clone()]
    );
    // The peer, not the compiled client, validates an explicit contract pin.
    let mut explicit = identity.clone();
    explicit["fingerprint"] = manifest["fingerprint"].clone();
    let pin = serde_json::to_string(&explicit).unwrap();
    assert_eq!(
        exchange(
            &[
                "--contract-pin",
                &pin,
                "--attach",
                "session",
                "--input",
                "manifest"
            ],
            &[],
            vec![
                (
                    json!({"tool":"attach","arguments":{"session":"session"},"contract":explicit}),
                    json!({"ok":true,"result":{}}),
                ),
                (
                    json!({"tool":"claim","arguments":{},"contract":explicit}),
                    json!({"ok":true,"result":{}}),
                ),
                (
                    json!({"tool":"manifest","arguments":{},"contract":explicit}),
                    discovered.clone(),
                ),
            ],
        ),
        vec![discovered]
    );
    let wrong = json!({"version":0});
    assert_eq!(
        exchange(
            &["batch"],
            &[json!({"tool":"manifest","contract":wrong})],
            vec![(
                json!({"tool":"manifest","arguments":{},"contract":wrong}),
                mismatch.clone(),
            )],
        ),
        vec![mismatch]
    );
}

#[test]
fn socket_pins_guard_ownership_and_terminal_mutations_after_reconnect() {
    let mut host = Host::start(&["--allow-control"]);
    let mut first = Connection::new(&host.socket);
    let manifest = first.call("manifest", json!({}));
    first.denied("manifest", json!({"unexpected":true}), "invalid_input");
    let spawned = first.call(
        "spawn",
        json!({"executable":"/bin/sh","args":["-c","read hold"]}),
    );
    let id = spawned["session"]["id"].clone();
    let mut wrong = manifest.clone();
    wrong["surface"] = json!("cli");
    writeln!(
        first.0.get_mut(),
        "{}",
        json!({"tool":"claim","contract":wrong})
    )
    .unwrap();
    assert_eq!(first.read()["error"]["code"], "contract_mismatch");
    let mut second = Connection::new(&host.socket);
    second.call("attach", json!({"session":id}));
    second.call("claim", json!({}));
    // A rejected claim must not acquire a writer lease.
    first.denied("claim", json!({}), "input_owned");
    for field in ["version", "surface", "fingerprint"] {
        let mut wrong = manifest.clone();
        wrong[field] = Value::Null;
        writeln!(
            second.0.get_mut(),
            "{}",
            json!({
                "tool":"resize", "arguments":{"columns":99,"rows":39}, "contract":wrong
            })
        )
        .unwrap();
        assert_eq!(second.read()["error"]["code"], "contract_mismatch");
    }
    let observed = second.call("observe", json!({}));
    assert_eq!(
        observed["session"]["columns"],
        spawned["session"]["columns"]
    );
    assert_eq!(observed["session"]["rows"], spawned["session"]["rows"]);
    second.disconnect();
    // A new connection must check its own supplied pin before attaching.
    let mut reconnected = Connection::new(&host.socket);
    writeln!(
        reconnected.0.get_mut(),
        "{}",
        json!({
            "tool":"attach", "arguments":{"session":id}, "contract":null
        })
    )
    .unwrap();
    assert_eq!(reconnected.read()["error"]["code"], "contract_mismatch");
    reconnected.denied("observe", json!({}), "not_attached");
    first.call("claim", json!({}));
    first.call("terminate", json!({}));
    host.stop();
}

#[test]
fn socket_workflow_enforces_attachment_permissions_and_input_lease() {
    let mut host = Host::start(&[
        "--allow",
        "spawn",
        "--allow",
        "workflow",
        "--allow",
        "send",
        "--allow",
        "terminate",
    ]);
    let mut writer = Connection::new(&host.socket);
    let spawned = writer.call("spawn", json!({"executable":"/bin/sh","args":["-c","read value; printf 'socket-flow:%s\\n' \"$value\"; read hold"]}));
    let id = &spawned["session"]["id"];
    let mut reader = Connection::new(&host.socket);
    reader.call("attach", json!({"session":id}));
    let request = json!({"timeout_ms":60000,"steps":[
        {"id":"input","session":id,"action":{"type":"input","bytes":[111,107,10],"guard":spawned["revisions"]}},
        {"id":"wait","session":id,"dependencies":["input"],"action":{"type":"wait","condition":{"visible_text":"socket-flow:ok"}}}
    ]});
    reader.denied("workflow", request.clone(), "input_required");
    reader.denied("workflow", json!({"steps":[
        {"id":"observation","session":id,"action":{"type":"capture"}},
        {"id":"triggered","session":id,"action":{"type":"input_from","bytes":[120],"step":"observation"}}
    ]}), "input_required");
    writer.call("claim", json!({}));
    let result = writer.call("workflow", request);
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(result["steps"][0]["result"]["bytes"], 3);
    assert!(result["steps"][0]["result"]["receipt"].is_object());
    let triggered = writer.call("workflow", json!({"steps":[
        {"id":"observation","session":id,"action":{"type":"capture"}},
        {"id":"triggered","session":id,"action":{"type":"input_from","bytes":[120],"step":"observation"}}
    ]}));
    assert_eq!(triggered["status"], "succeeded", "{triggered}");
    assert_eq!(triggered["steps"][1]["result"]["bytes"], 1);
    assert!(triggered["steps"][1]["result"]["receipt"].is_object());
    let other = Connection::new(&host.socket).call(
        "spawn",
        json!({"executable":"/bin/sh","args":["-c","read hold"]}),
    );
    reader.denied(
        "workflow",
        json!({"steps":[
            {"id":"foreign","session":other["session"]["id"],"action":{"type":"capture"}}
        ]}),
        "not_attached",
    );
    let observed = reader.call(
        "workflow",
        json!({"steps":[
            {"id":"read","session":id,"action":{"type":"capture"}}
        ]}),
    );
    assert_eq!(observed["steps"][0]["status"], "succeeded");
    writer.send("workflow", json!({"steps":[
        {"id":"wait","session":id,"action":{"type":"wait","condition":{"visible_text":"never-produced"}}},
        {"id":"later","session":id,"action":{"type":"input_from","bytes":[120,10],"step":"wait"}}
    ]}));
    writer.disconnect();
    reader.call("claim", json!({}));
    assert_eq!(
        reader.call("diagnostics", json!({}))["pty"]["accepted_input_bytes"],
        4
    );
    reader.call("terminate", json!({}));
    host.stop();

    let mut host = Host::start(&["--allow", "spawn", "--allow", "workflow"]);
    let mut connection = Connection::new(&host.socket);
    let spawned = connection.call(
        "spawn",
        json!({"executable":"/bin/sh","args":["-c","read hold"]}),
    );
    connection.call("claim", json!({}));
    for action in [
        json!({"type":"input","bytes":[120],"guard":{}}),
        json!({"type":"input_from","bytes":[120],"step":"observation"}),
    ] {
        connection.denied(
            "workflow",
            json!({"steps":[
                {"id":"observation","session":spawned["session"]["id"],"action":{"type":"capture"}},
                {"id":"input","session":spawned["session"]["id"],"action":action}
            ]}),
            "permission_denied",
        );
    }
    let observed = connection.call(
        "workflow",
        json!({"steps":[
            {"id":"observation","session":spawned["session"]["id"],"action":{"type":"capture"}}
        ]}),
    );
    assert_eq!(observed["status"], "succeeded", "{observed}");
    assert_eq!(
        connection.call("diagnostics", json!({}))["pty"]["accepted_input_bytes"],
        0
    );
    host.stop();

    let mut host = Host::start(&["--allow", "spawn", "--allow", "send"]);
    let mut connection = Connection::new(&host.socket);
    let spawned = connection.call(
        "spawn",
        json!({"executable":"/bin/sh","args":["-c","read hold"]}),
    );
    connection.call("claim", json!({}));
    for action in [
        json!({"type":"capture"}),
        json!({"type":"input","bytes":[120],"guard":{}}),
        json!({"type":"input_from","bytes":[120],"step":"observation"}),
    ] {
        connection.denied(
            "workflow",
            json!({"steps":[
                {"id":"observation","session":spawned["session"]["id"],"action":{"type":"capture"}},
                {"id":"action","session":spawned["session"]["id"],"action":action}
            ]}),
            "permission_denied",
        );
    }
    assert_eq!(
        connection.call("diagnostics", json!({}))["pty"]["accepted_input_bytes"],
        0
    );
    host.stop();
}
