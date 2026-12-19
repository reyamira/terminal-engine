use std::{process::Command, time::Duration};
use terminal_engine_remote::{
    Access, Client, Host, InputStatus, Launch, Network, Request, RouteKind, SecretKey, Server,
    mobility::RecoveryEvent, recovery::Controller, target::Target,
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
    let session = server.sessions().await?[0];
    let client = Client::connect(Network::direct(key.clone()), server.addr()).await?;
    let mut health = client.subscribe_continuous_route_health();
    let control = Controller::attach(client.clone(), session, Default::default()).await?;
    for cycle in 0..8 {
        health
            .wait_for(|route| route.selected == Some(RouteKind::Direct))
            .await?;
        assert!(client.path_stats().await?.iter().any(|path| path.selected));
        control.claim_writer().await?;
        let mut changes = server.subscribe_active();
        let writer = loop {
            if let Some(active) = server
                .active()
                .into_iter()
                .find(|link| link.session == Some(session))
            {
                break active.id;
            }
            changes.changed().await?;
        };
        assert!(server.disconnect(writer));
        health.wait_for(|route| !route.connected).await?;
        control.recover(RecoveryEvent::Retry).await?;
        assert!(matches!(
            client
                .call(Request::Resize {
                    columns: 81,
                    rows: 25
                })
                .await,
            Err(terminal_engine_remote::Error::Invalid(_))
        ));
        while !server
            .active()
            .iter()
            .any(|entry| entry.id != writer && entry.session == Some(session))
        {
            changes.changed().await?;
        }
        #[cfg(target_os = "linux")]
        if cycle == 0 || cycle == 7 {
            let descriptors = std::fs::read_dir("/proc/self/fd")?.count();
            let tasks = std::fs::read_dir("/proc/self/task")?.count();
            println!(
                "replacement {}: {descriptors} descriptors, {tasks} threads",
                cycle + 1
            );
        }
    }
    client.close().await;
    drop(control);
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
            .screen_text()?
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
