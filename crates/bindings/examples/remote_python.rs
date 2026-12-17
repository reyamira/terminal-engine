//! Run generated Python remote contracts against one private direct host.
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
    let config =
        serde_json::json!({"writer":options(&writer),"observer":options(&observer)}).to_string();
    let status = tokio::task::spawn_blocking(move || {
        Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/python/remote-proof.py"
            ))
            .env("TERMINAL_ENGINE_REMOTE_PROOF_OPTIONS", config)
            .status()
    })
    .await??;
    server.shutdown().await;
    if !status.success() {
        return Err("generated Python remote proof failed".into());
    }
    Ok(())
}
