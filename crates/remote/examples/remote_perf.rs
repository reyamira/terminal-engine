//! Direct local QUIC plus a real raw echo PTY. Reports a combined client/host process.
use std::{
    process::Command,
    time::{Duration, Instant},
};
use terminal_engine_remote::{
    Access, Change, Client, Cursor, Delta, Host, Launch, Network, Request, Response, SecretKey,
    Server, Uuid,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), measure()).await??;
    Ok(())
}

async fn measure() -> Result<()> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "stty raw -echo && printf R && exec cat"]);
    let key = SecretKey::generate();
    let host = Host::new(vec![Launch {
        command,
        options: Default::default(),
        history: None,
    }])?;
    let server = Server::bind(
        Network::direct(SecretKey::generate()),
        host,
        [(key.public(), Access::ALL)].into(),
        None,
    )
    .await?;
    let client = Client::connect(Network::direct(key), server.addr()).await?;
    let Response::Sessions(ids) = client.call(Request::List).await? else {
        return Err("list failed".into());
    };
    client.call(Request::Attach { session: ids[0] }).await?;
    client.call(Request::Claim).await?;
    let mut replica = terminal_engine_remote::Replica::new();
    replica.sync(&client).await?;
    while replica
        .session()?
        .read("screen", "plain")?
        .trim()
        .is_empty()
    {
        replica.watch(&client).await?;
    }
    let mut cursor = replica.cursor().unwrap();
    let mut samples = Vec::new();
    for _ in 0..101 {
        let start = Instant::now();
        echo(&client, &mut cursor, 1).await?;
        samples.push(start.elapsed().as_micros());
    }
    samples.sort_unstable();
    println!("echo_median_us={} echo_p95_us={}", samples[50], samples[95]);
    let start = Instant::now();
    for _ in 0..16 {
        echo(&client, &mut cursor, 65536).await?;
    }
    println!("echo_MiB_per_s={:.2}", 1.0 / start.elapsed().as_secs_f64());
    client.disconnect().await;
    let start = Instant::now();
    client.reconnect().await?;
    let Response::Update(update) = client
        .call(Request::Sync {
            since: Some(cursor),
        })
        .await?
    else {
        return Err("sync failed".into());
    };
    assert_eq!(update.cursor, cursor);
    println!("reattach_and_sync_us={}", start.elapsed().as_micros());
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines().filter(|line| {
            line.starts_with("Threads:") || line.starts_with("VmRSS:") || line.starts_with("VmHWM:")
        }) {
            println!("{line}");
        }
    }
    client.close().await;
    server.shutdown().await;
    Ok(())
}

async fn echo(client: &Client, cursor: &mut Cursor, count: usize) -> Result<()> {
    client
        .call(Request::Input {
            id: Uuid::new_v4(),
            bytes: vec![b'x'; count],
        })
        .await?;
    let mut total = 0;
    while total < count {
        let Response::Update(update) = client.call(Request::Watch { since: *cursor }).await? else {
            return Err("watch failed".into());
        };
        let Change::Delta(events) = update.change else {
            return Err("unexpected journal gap".into());
        };
        *cursor = update.cursor;
        for event in events {
            if let Delta::Output(data) = event {
                assert!(data.iter().all(|b| *b == b'x'));
                total += data.len();
            }
        }
    }
    assert_eq!(total, count);
    Ok(())
}
