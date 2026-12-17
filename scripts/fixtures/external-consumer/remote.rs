use std::{process::Command, time::Duration};
use terminal_engine_remote::{
    Access, Client, Host, Launch, Network, Replica, Request, Response, SecretKey, Server, Uuid,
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
    let client = Client::connect(Network::direct(key), server.addr()).await?;
    let Response::Sessions(ids) = client.call(Request::List).await? else {
        panic!("session list")
    };
    client.call(Request::Attach { session: ids[0] }).await?;
    let mut replica = Replica::new();
    replica.sync(&client).await?;
    client.call(Request::Claim).await?;
    client
        .call(Request::Input {
            id: Uuid::new_v4(),
            bytes: b"remote\n".to_vec(),
        })
        .await?;
    while !replica.is_complete() {
        replica.watch(&client).await?;
    }
    assert_eq!(replica.exit_code(), Some(7));
    assert!(
        replica
            .session()?
            .read("screen", "plain")?
            .contains("got:remote")
    );
    let Response::History(page) = client
        .call(Request::History {
            after: None,
            limit: 1,
        })
        .await?
    else {
        panic!("history page")
    };
    assert_eq!(page.entries[0].output.text(), Some("got:remote"));
    client.close().await;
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
