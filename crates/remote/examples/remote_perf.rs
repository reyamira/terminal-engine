//! Local QUIC and a genuine raw echo PTY, in one client/host process.
//! `--quick` reduces only the workload. `--route-change` adds an isolated Linux
//! relay/UDP-blackhole experiment (requires `unshare`, `ip`, and `nft`).
//! `--sustained` adds paced concurrent input, output, and receipt traffic to it.
use std::{
    process::Command,
    time::{Duration, Instant},
};
use terminal_engine::{InputDeliveryState, InputReceipt};
use terminal_engine_remote::{
    Access, Change, Client, Cursor, Delta, Host, InputStatus, Launch, Network, Replica, Request,
    Response, SecretKey, Server, Uuid,
};

#[cfg(target_os = "linux")]
#[path = "remote_perf/routes.rs"]
mod routes;
#[cfg(target_os = "linux")]
#[path = "remote_perf/traffic.rs"]
mod traffic;

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

#[derive(Clone, Copy)]
struct Workload {
    samples: usize,
    bulk_chunks: usize,
    chunk_bytes: usize,
    recovery_window: Duration,
}

fn main() -> Result<()> {
    let mut quick = false;
    let mut route_change = false;
    let mut sustained = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--quick" => quick = true,
            "--route-change" => route_change = true,
            "--sustained" => sustained = true,
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    if sustained && !route_change {
        return Err("--sustained requires --route-change".into());
    }
    if route_change {
        #[cfg(target_os = "linux")]
        routes::isolate()?;
        #[cfg(not(target_os = "linux"))]
        return Err("--route-change requires Linux".into());
    }
    let workload = if quick {
        Workload {
            samples: 33,
            bulk_chunks: 4,
            chunk_bytes: 4096,
            recovery_window: Duration::from_secs(2),
        }
    } else {
        Workload {
            samples: 101,
            bulk_chunks: 16,
            chunk_bytes: 65536,
            recovery_window: Duration::from_secs(8),
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        #[cfg(target_os = "linux")]
        if route_change {
            return tokio::time::timeout(
                Duration::from_secs(55),
                routes::measure(workload, sustained),
            )
            .await?;
        }
        tokio::time::timeout(Duration::from_secs(20), measure(workload)).await?
    })
}

fn launch() -> Launch {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "stty raw -echo && printf R && exec cat"]);
    Launch {
        command,
        options: Default::default(),
        history: None,
    }
}

async fn attach(client: &Client) -> Result<Cursor> {
    let Response::Sessions(ids) = client.call(Request::List).await? else {
        return Err("list failed".into());
    };
    client.call(Request::Attach { session: ids[0] }).await?;
    client.call(Request::Claim).await?;
    let mut replica = Replica::new();
    replica.sync(client).await?;
    while replica
        .session()?
        .read("screen", "plain")?
        .trim()
        .is_empty()
    {
        replica.watch(client).await?;
    }
    Ok(replica.cursor().unwrap())
}

async fn measure(workload: Workload) -> Result<()> {
    let key = SecretKey::generate();
    let server = Server::bind(
        Network::direct(SecretKey::generate()),
        Host::new(vec![launch()])?,
        [(key.public(), Access::ALL)].into(),
        None,
    )
    .await?;
    let result = async {
        let client = Client::connect(Network::direct(key), server.addr()).await?;
        let result = async {
            let mut cursor = attach(&client).await?;
            latency(&client, &mut cursor, workload.samples, "direct").await?;
            let start = Instant::now();
            for _ in 0..workload.bulk_chunks {
                echo(&client, &mut cursor, workload.chunk_bytes).await?;
            }
            let bytes = workload.bulk_chunks * workload.chunk_bytes;
            println!(
                "bulk_bytes={bytes} echo_MiB_per_s={:.2}",
                bytes as f64 / 1048576.0 / start.elapsed().as_secs_f64()
            );
            let evidence = echo(&client, &mut cursor, 1).await?;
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
            receipt(&client, evidence).await?;
            println!("receipt_after_reconnect=delivered no_input_replay=true");
            if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
                for line in status.lines().filter(|line| {
                    line.starts_with("Threads:")
                        || line.starts_with("VmRSS:")
                        || line.starts_with("VmHWM:")
                }) {
                    println!("{line}");
                }
            }
            Ok(())
        }
        .await;
        client.close().await;
        result
    }
    .await;
    server.shutdown().await;
    result
}

async fn latency(client: &Client, cursor: &mut Cursor, count: usize, label: &str) -> Result<()> {
    let mut samples = Vec::with_capacity(count);
    for _ in 0..count {
        let start = Instant::now();
        echo(client, cursor, 1).await?;
        samples.push(start.elapsed().as_micros());
    }
    samples.sort_unstable();
    let percentile = |percent: usize| samples[(count * percent).div_ceil(100) - 1];
    println!(
        "phase={label} samples={count} echo_median_us={} echo_p95_us={} echo_p99_us={} echo_max_us={}",
        percentile(50),
        percentile(95),
        percentile(99),
        samples[count - 1]
    );
    Ok(())
}

async fn receipt(client: &Client, evidence: (Uuid, InputReceipt)) -> Result<()> {
    let Response::Input(InputStatus::Accepted { receipt, delivery }) =
        client.call(Request::Receipt { id: evidence.0 }).await?
    else {
        return Err("accepted receipt missing".into());
    };
    assert_eq!(receipt, evidence.1);
    assert_eq!(delivery.accepted_bytes, receipt.end - receipt.start);
    assert_eq!(delivery.delivered_bytes, delivery.accepted_bytes);
    assert_eq!(delivery.state, InputDeliveryState::Delivered);
    Ok(())
}

async fn echo(client: &Client, cursor: &mut Cursor, count: usize) -> Result<(Uuid, InputReceipt)> {
    let id = Uuid::new_v4();
    let Response::Input(InputStatus::Accepted { receipt, delivery }) = client
        .call(Request::Input {
            id,
            bytes: vec![b'x'; count],
        })
        .await?
    else {
        return Err("input not accepted".into());
    };
    assert_eq!(receipt.end - receipt.start, count as u64);
    assert_eq!(delivery.accepted_bytes, count as u64);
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
    Ok((id, receipt))
}
