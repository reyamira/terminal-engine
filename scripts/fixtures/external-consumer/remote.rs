use std::{process::Command, time::Duration};
use terminal_engine_remote::{
    Access, Host, InputStatus, Launch, Network, SecretKey, Server, target::Target,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tokio::time::timeout(Duration::from_secs(10), run()).await??;
    Ok(())
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let key = SecretKey::generate();
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "read line; printf '\\033]133;C\\007got:%s\\033]133;D;0\\007' \"$line\"; exit 7",
    ]);
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history.redb");
    let archive = terminal_engine::document::Archive::open(&path, Default::default())?;
    let host = Host::with_archive(
        vec![Launch {
            command,
            options: Default::default(),
            history: Some(Default::default()),
        }],
        false,
        archive.clone(),
    )?;
    let server = Server::bind(
        Network::direct(SecretKey::generate()),
        host,
        [(key.public(), Access::ALL)].into(),
        None,
    )
    .await?;
    let source = Target::remote(Network::direct(key), server.addr()).await?;
    let ids = source.sessions().await?;
    let mut terminal = source.attach(ids[0]).await?;
    terminal.claim().await?;
    let (id, status) = terminal.send("remote\n").await?;
    assert!(matches!(status, InputStatus::Accepted { .. }));
    while !terminal.replica().is_complete() {
        terminal.watch().await?;
    }
    assert_eq!(terminal.replica().exit_code(), Some(7));
    assert!(matches!(
        terminal.receipt(id).await?,
        InputStatus::Accepted { .. }
    ));
    assert!(
        terminal
            .replica()
            .session()?
            .read("screen", "plain")?
            .contains("got:remote")
    );
    let page = terminal.history(None, 1).await?;
    assert_eq!(page.entries[0].output.text(), Some("got:remote"));
    terminal.close().await?;
    server.shutdown().await;
    archive.flush()?;
    drop(archive);
    let archive = terminal_engine::document::Archive::open(&path, Default::default())?;
    let records = archive.page(0, 2)?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].1.source, ids[0]);
    assert_eq!(records[0].1.output.text(), Some("got:remote"));
    println!("Remote PTY, replica, exit and durable history verified");
    Ok(())
}
