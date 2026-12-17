//! Opt-in, route-free local relay fault measurement. Never changes the host network.
use std::{net::Ipv4Addr, process::Command};

use futures_util::StreamExt;
use iroh::endpoint::{PathEvent, PathEventStream};
use terminal_engine_remote::{Lifecycle, RelayUrl};

use super::*;

const NAMESPACE: &str = "TERMINAL_ENGINE_PERF_PARENT_NETNS";
const TABLE: &str = "terminal_engine_remote_perf";

fn command(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program).args(args).output()?;
    if !output.status.success() {
        return Err(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// Reexecute before creating any threads. Refuse to touch the original namespace.
pub(super) fn isolate() -> Result<()> {
    let namespace = std::fs::read_link("/proc/self/ns/net")?;
    if let Some(parent) = std::env::var_os(NAMESPACE) {
        if namespace.as_os_str() == parent {
            return Err("network namespace isolation failed".into());
        }
        let links = command("ip", &["-brief", "link"])?;
        if links
            .lines()
            .any(|line| line.split_whitespace().next() != Some("lo"))
        {
            return Err("route experiment requires a loopback-only namespace".into());
        }
        command("ip", &["link", "set", "lo", "up"])?;
        println!(
            "isolation=private_loopback_netns namespace={}",
            namespace.display()
        );
        return Ok(());
    }
    let status = Command::new("unshare")
        .args(["--user", "--map-root-user", "--net", "--"])
        .arg(std::env::current_exe()?)
        .args(std::env::args_os().skip(1))
        .env(NAMESPACE, namespace.as_os_str())
        .status()?;
    std::process::exit(status.code().unwrap_or(1));
}

struct Firewall;
impl Firewall {
    fn new() -> Result<Self> {
        command("nft", &["add", "table", "inet", TABLE])?;
        let firewall = Self;
        command(
            "nft",
            &[
                "add",
                "chain",
                "inet",
                TABLE,
                "output",
                "{ type filter hook output priority 0; policy accept; }",
            ],
        )?;
        Ok(firewall)
    }

    fn block_udp(&self) -> Result<()> {
        command(
            "nft",
            &[
                "add", "rule", "inet", TABLE, "output", "meta", "l4proto", "udp", "counter", "drop",
            ],
        )?;
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        command("nft", &["flush", "chain", "inet", TABLE, "output"])?;
        Ok(())
    }

    fn dropped_packets(&self) -> Result<u64> {
        let rules = command("nft", &["list", "chain", "inet", TABLE, "output"])?;
        let mut words = rules
            .split_whitespace()
            .skip_while(|word| *word != "packets");
        words.next();
        let count: u64 = words.next().ok_or("missing UDP drop counter")?.parse()?;
        if count == 0 {
            return Err("UDP blackhole did not drop any packets".into());
        }
        Ok(count)
    }
}
impl Drop for Firewall {
    fn drop(&mut self) {
        let _ = command("nft", &["delete", "table", "inet", TABLE]);
    }
}

pub(super) async fn measure(workload: Workload, sustained: bool) -> Result<()> {
    let firewall = Firewall::new()?;
    let mut config = iroh_relay::server::ServerConfig::default();
    config.relay = Some(iroh_relay::server::RelayConfig::new((
        Ipv4Addr::LOCALHOST,
        0,
    )));
    let relay = iroh_relay::server::Server::spawn(config).await?;
    let url: RelayUrl = format!(
        "http://{}",
        relay.http_addr().ok_or("missing relay address")?
    )
    .parse()?;
    let result = async {
        for fast in [false, true] {
            for notified in [false, true] {
                case(&url, &firewall, workload, fast, notified, sustained).await?;
            }
        }
        Ok(())
    }
    .await;
    relay.shutdown().await?;
    result
}

async fn selected(events: &mut PathEventStream, direct: bool) -> Result<()> {
    while let Some(event) = events.next().await {
        match event {
            PathEvent::Selected { remote_addr, .. } if remote_addr.is_ip() == direct => {
                return Ok(());
            }
            PathEvent::Lagged { missed, .. } => {
                return Err(format!("lost {missed} path events").into());
            }
            _ => {}
        }
    }
    Err("path event stream ended before selection".into())
}

async fn case(
    url: &RelayUrl,
    firewall: &Firewall,
    workload: Workload,
    fast: bool,
    notified: bool,
    sustained: bool,
) -> Result<()> {
    println!(
        "case={} fast_failover={fast} sustained={sustained} recovery_window_ms={}",
        if notified { "notified" } else { "silent" },
        workload.recovery_window.as_millis()
    );
    let key = SecretKey::generate();
    let endpoint = bind(SecretKey::generate(), url, fast).await?;
    let host = std::sync::Arc::new(Host::new(vec![launch()])?);
    let server = Server::on_shared_endpoint(
        endpoint.clone(),
        host.clone(),
        [(key.public(), Access::ALL)].into(),
        None,
    )?;
    let result = async {
        let client_endpoint = bind(key, url, fast).await?;
        let connected = Client::connect_on(
            client_endpoint.clone(),
            iroh::EndpointAddr::from(server.addr().id).with_relay_url(url.clone()),
        )
        .await;
        let client = match connected {
            Ok(client) => client,
            Err(error) => {
                client_endpoint.close().await;
                return Err(error.into());
            }
        };
        let result = exercise(
            &server, &host, &client, firewall, workload, notified, sustained,
        )
        .await;
        client.close().await;
        client_endpoint.close().await;
        result
    }
    .await;
    let restored = firewall.restore();
    server.shutdown().await;
    endpoint.close().await;
    result?;
    restored
}

async fn bind(secret: SecretKey, url: &RelayUrl, fast: bool) -> Result<iroh::Endpoint> {
    let network = Network {
        secret,
        relays: vec![url.clone()],
    };
    Ok(if fast {
        network.bind_with_fast_failover().await?
    } else {
        network.bind().await?
    })
}

async fn exercise(
    server: &Server,
    host: &Host,
    client: &Client,
    firewall: &Firewall,
    workload: Workload,
    notified: bool,
    sustained: bool,
) -> Result<()> {
    let mut cursor = attach(client).await?;
    let mut events = client.path_events().await?;
    if !client
        .paths()
        .await?
        .iter()
        .any(|path| path.direct && path.selected)
    {
        tokio::time::timeout(Duration::from_secs(8), selected(&mut events, true)).await??;
    }
    // Fresh subscription prevents setup selection events from contaminating fault timing.
    let mut events = client.path_events().await?;
    let active = server.active();
    assert_eq!(active.len(), 1);
    let generation = client.diagnostics().await["generation"].clone();
    let session = active[0].session.ok_or("active session missing")?;
    assert_eq!(host.writer(session).await?, Some(active[0].id));
    latency(client, &mut cursor, workload.samples, "direct_before_fault").await?;
    let before = echo(client, &mut cursor, 1).await?;
    receipt(client, before).await?;
    let paths = client.paths().await?;
    let direct = paths.iter().filter(|path| path.direct).count();
    let relay = paths.iter().filter(|path| path.remote.is_relay()).count();
    assert!(
        direct > 0 && relay > 0,
        "expected concurrent direct and relay paths"
    );
    println!("open_direct_paths={direct} open_relay_paths={relay}");
    if sustained {
        sustained_migration(
            client,
            firewall,
            workload,
            notified,
            &mut cursor,
            &mut events,
        )
        .await?;
    } else {
        firewall.block_udp()?;
        assert!(
            client
                .paths()
                .await?
                .iter()
                .any(|path| path.direct && path.selected)
        );
        let fault = Instant::now();
        // Submit a mutation before notification and before waiting for fallback. Never replay it.
        let ((evidence, echo_us), selection_us) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::try_join!(biased;
            async {
                let evidence = echo(client, &mut cursor, 1).await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>((evidence, fault.elapsed().as_micros()))
            },
            async {
                if notified {
                    let start = Instant::now();
                    client.network_change().await?;
                    println!("network_change_call_us={}", start.elapsed().as_micros());
                }
                selected(&mut events, false).await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(fault.elapsed().as_micros())
            },
        )
    }).await??;
        println!(
            "fallback_selected_us={selection_us} fault_echo_us={echo_us} udp_dropped_packets={}",
            firewall.dropped_packets()?
        );
        receipt(client, before).await?;
        receipt(client, evidence).await?;
        latency(client, &mut cursor, workload.samples, "relay_after_fault").await?;
        let recovery = Instant::now();
        firewall.restore()?;
        let (echo_us, direct_us) = tokio::try_join!(
            async {
                let evidence = echo(client, &mut cursor, 1).await?;
                let elapsed = recovery.elapsed().as_micros();
                receipt(client, evidence).await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(elapsed)
            },
            async {
                if notified {
                    client.network_change().await?;
                }
                match tokio::time::timeout(workload.recovery_window, selected(&mut events, true))
                    .await
                {
                    Ok(result) => {
                        result?;
                        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(Some(
                            recovery.elapsed().as_micros(),
                        ))
                    }
                    Err(_) => Ok(None),
                }
            },
        )?;
        println!(
            "recovery_echo_us={echo_us} direct_recovery_us={} observation_window_ms={}",
            direct_us
                .map(|value| value.to_string())
                .unwrap_or_else(|| "not_observed".into()),
            workload.recovery_window.as_millis()
        );
        if direct_us.is_some() {
            latency(client, &mut cursor, workload.samples, "direct_recovered").await?;
        }
    }
    let after = server.active();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, active[0].id);
    assert_eq!(after[0].peer, active[0].peer);
    assert_eq!(after[0].session, active[0].session);
    assert_eq!(client.diagnostics().await["generation"], generation);
    assert_eq!(client.lifecycle(), Lifecycle::Connected);
    assert_eq!(host.writer(session).await?, Some(active[0].id));
    receipt(client, before).await?;
    println!(
        "same_connection=true same_writer=true receipt_ranges_unchanged=true exact_echo_bytes=true no_input_replay=true"
    );
    Ok(())
}

async fn sustained_migration(
    client: &Client,
    firewall: &Firewall,
    workload: Workload,
    notified: bool,
    cursor: &mut Cursor,
    events: &mut PathEventStream,
) -> Result<()> {
    let (phase, phases) = tokio::sync::watch::channel(traffic::Phase::Direct);
    let (progress, mut observed) = tokio::sync::watch::channel(traffic::Progress::default());
    let migration = async {
        observed.wait_for(|value| value.frames >= 4).await?;
        firewall.block_udp()?;
        assert!(
            client
                .paths()
                .await?
                .iter()
                .any(|path| path.direct && path.selected)
        );
        let fault = Instant::now();
        phase.send_replace(traffic::Phase::Fault(fault));
        let selection_us = tokio::time::timeout(Duration::from_secs(10), async {
            if notified {
                let start = Instant::now();
                client.network_change().await?;
                println!("network_change_call_us={}", start.elapsed().as_micros());
            }
            selected(events, false).await?;
            let selection_us = fault.elapsed().as_micros();
            observed
                .wait_for(|value| value.fault_frames >= workload.samples)
                .await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(selection_us)
        })
        .await??;
        println!(
            "fallback_selected_us={selection_us} fault_echo_us={} udp_dropped_packets={}",
            observed.borrow().fault_echo_us.unwrap(),
            firewall.dropped_packets()?,
        );
        let recovery = Instant::now();
        firewall.restore()?;
        phase.send_replace(traffic::Phase::Recovery(recovery));
        if notified {
            client.network_change().await?;
        }
        let direct_us =
            match tokio::time::timeout(workload.recovery_window, selected(events, true)).await {
                Ok(result) => {
                    result?;
                    Some(recovery.elapsed().as_micros())
                }
                Err(_) => None,
            };
        tokio::time::timeout(
            Duration::from_secs(10),
            observed.wait_for(|value| value.recovery_frames >= workload.samples),
        )
        .await??;
        println!(
            "recovery_echo_us={} direct_recovery_us={} observation_window_ms={}",
            observed.borrow().recovery_echo_us.unwrap(),
            direct_us
                .map(|value| value.to_string())
                .unwrap_or_else(|| "not_observed".into()),
            workload.recovery_window.as_millis(),
        );
        phase.send_replace(traffic::Phase::Stop);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    };
    tokio::try_join!(
        traffic::run(client, cursor, workload.chunk_bytes, phases, progress),
        migration,
    )?;
    Ok(())
}
