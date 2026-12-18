use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{Read, Write},
    process::{Command, Stdio},
    time::Duration,
};
use terminal_engine::SessionOptions;
use terminal_engine_remote::{
    Access, Client, Host, Launch, Network, Request, Response, SecretKey, Server, Uuid,
    generate_key, read_key,
};

struct Process(std::process::Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn remote_cli_keeps_one_attachment_and_claim_for_batch_calls() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let directory = tempfile::tempdir().unwrap();
        let key_file = directory.path().join("client.key");
        let peer = generate_key(&key_file).unwrap();
        let mut child = Command::new("/bin/sh");
        child.args([
            "-c",
            "IFS= read -r value; printf 'cli:%s\\n' \"$value\"; IFS= read -r hold",
        ]);
        let host = Host::new(vec![Launch {
            command: child,
            options: {
                let mut options = SessionOptions::default();
                options.shell_integration = false;
                options
            },
            history: Some(Default::default()),
        }])
        .unwrap();
        let server = Server::bind(
            Network::direct(SecretKey::from_bytes(&[81; 32])),
            host,
            HashMap::from([(peer, Access::ALL)]),
            None,
        )
        .await
        .unwrap();
        let address_file = directory.path().join("host.json");
        std::fs::write(&address_file, serde_json::to_vec(&server.addr()).unwrap()).unwrap();
        let discovery =
            Client::connect(Network::direct(read_key(&key_file).unwrap()), server.addr())
                .await
                .unwrap();
        let Response::Sessions(sessions) = discovery.call(Request::List).await.unwrap() else {
            panic!("list response")
        };
        discovery.close().await;
        let id = Uuid::new_v4();
        let process = Command::new(env!("CARGO_BIN_EXE_terminal-engine-operations"))
            .args(["--allow-control", "remote", "--key-file"])
            .arg(&key_file)
            .arg("--endpoint-file")
            .arg(&address_file)
            .arg("--attach")
            .arg(sessions[0].to_string())
            .args(["--claim", "batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut process = Process(process);
        let mut input = process.0.stdin.take().unwrap();
        for value in [
            json!({"tool":"list"}),
            json!({"tool":"sync"}),
            json!({"tool":"resize","arguments":{"columns":93,"rows":33}}),
            json!({"tool":"send","arguments":{"id":id,"text":"hello\n"}}),
            json!({"tool":"receipt","arguments":{"id":id}}),
            json!({"tool":"history","arguments":{"limit":10}}),
            json!({"tool":"release"}),
        ] {
            writeln!(input, "{value}").unwrap();
        }
        drop(input);
        let mut stdout = process.0.stdout.take().unwrap();
        let output = tokio::task::spawn_blocking(move || {
            let mut output = Vec::new();
            stdout.read_to_end(&mut output).unwrap();
            output
        })
        .await
        .unwrap();
        assert!(process.0.wait().unwrap().success());
        let responses: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(responses.len(), 7);
        for response in &responses {
            assert_eq!(response["ok"], true, "{response}");
        }
        assert_eq!(responses[0]["result"]["sessions"][0], json!(sessions[0]));
        assert!(responses[1]["result"]["update"]["change"]["full"].is_string());
        assert_eq!(
            responses[3]["result"]["input"]["accepted"]["receipt"],
            responses[4]["result"]["input"]["accepted"]["receipt"]
        );
        assert!(responses[3]["result"]["input"]["accepted"].is_object());
        server.shutdown().await;
    })
    .await
    .expect("bounded real remote CLI batch");
}
