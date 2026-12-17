//! Run a generated-language client against one private direct host; Python is the default.
use std::{collections::HashMap, process::Command};
use terminal_engine_remote::{Access, Host, Launch, Network, SecretKey, Server};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let writer = SecretKey::generate();
    let observer = SecretKey::generate();
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "stty -echo; printf 'ready\\n'; while IFS= read -r line; do printf '\\033]133;C\\007reply:%s\\n\\033]133;D;0\\007' \"$line\"; done"]);
    let host = Host::with_semantic_history(
        vec![Launch {
            command,
            options: Default::default(),
            history: None,
        }],
        8,
    )?;
    let server = Server::bind(
        Network::direct(SecretKey::generate()),
        host,
        HashMap::from([
            (writer.public(), Access::ALL),
            (observer.public(), Access::default()),
        ]),
        None,
    )
    .await?;
    let address = server.addr();
    let options = |key: &SecretKey| {
        serde_json::json!({
            "secret_key": key.to_bytes(), "host_id": address.id.to_string(),
            "direct_addresses": address.ip_addrs().map(ToString::to_string).collect::<Vec<_>>(), "relay_url": null,
        })
    };
    let child: Vec<_> = std::env::args_os().skip(1).collect();
    let host_id = address.id.to_string();
    let addresses = address
        .ip_addrs()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let hex_key = |key: &SecretKey| {
        key.to_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let writer_key = hex_key(&writer);
    let observer_key = hex_key(&observer);
    let config =
        serde_json::json!({"writer":options(&writer),"observer":options(&observer)}).to_string();
    let status = tokio::task::spawn_blocking(move || {
        let mut command = if let Some(program) = child.first() {
            let mut command = Command::new(program);
            command.args(&child[1..]);
            command
        } else {
            let mut command = Command::new("python3");
            command.arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/python/remote-proof.py"
            ));
            command
        };
        command
            .env("TERMINAL_ENGINE_REMOTE_PROOF_OPTIONS", config)
            .env("TERMINAL_ENGINE_REMOTE_PROOF_HOST_ID", host_id)
            .env("TERMINAL_ENGINE_REMOTE_PROOF_ADDRESSES", addresses)
            .env("TERMINAL_ENGINE_REMOTE_PROOF_WRITER_KEY", writer_key)
            .env("TERMINAL_ENGINE_REMOTE_PROOF_OBSERVER_KEY", observer_key)
            .status()
    })
    .await??;
    server.shutdown().await;
    if !status.success() {
        return Err("generated remote client proof failed".into());
    }
    Ok(())
}
