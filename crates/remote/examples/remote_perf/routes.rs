//! Opt-in, route-free local relay fault measurement. Never changes the host network.
use std::{net::Ipv4Addr, process::Command};

use futures_util::StreamExt;
use iroh::endpoint::{PathEvent, PathEventStream};
use terminal_engine_remote::{CHUNK, Files, Lifecycle, RelayUrl};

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

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Wire {
    packets: u64,
    bytes: u64,
}

impl Wire {
    fn since(self, before: Self) -> Result<Self> {
        Ok(Self {
            packets: self
                .packets
                .checked_sub(before.packets)
                .ok_or("wire packet counter decreased")?,
            bytes: self
                .bytes
                .checked_sub(before.bytes)
                .ok_or("wire byte counter decreased")?,
        })
    }
}

struct WireSnapshot {
    sampled_at: Instant,
    udp: Wire,
    tcp: Wire,
}

impl WireSnapshot {
    fn from_nft(value: &serde_json::Value, started: Instant, finished: Instant) -> Result<Self> {
        Ok(Self {
            // nft does not expose its capture time. Align both samples to command midpoints.
            sampled_at: started + finished.duration_since(started) / 2,
            udp: named_counter(value, "wire_udp")?,
            tcp: named_counter(value, "wire_tcp")?,
        })
    }

    fn since(self, before: Self) -> Result<IdleMeasurement> {
        let elapsed = self
            .sampled_at
            .checked_duration_since(before.sampled_at)
            .filter(|elapsed| !elapsed.is_zero())
            .ok_or("idle counter snapshots have no positive interval")?;
        Ok(IdleMeasurement {
            elapsed,
            udp: self.udp.since(before.udp)?,
            tcp: self.tcp.since(before.tcp)?,
        })
    }
}

struct IdleMeasurement {
    elapsed: Duration,
    udp: Wire,
    tcp: Wire,
}

impl IdleMeasurement {
    fn bytes_per_second(&self) -> f64 {
        (self.udp.bytes as f64 + self.tcp.bytes as f64) / self.elapsed.as_secs_f64()
    }
}

fn named_counter(value: &serde_json::Value, name: &str) -> Result<Wire> {
    let counter = value["nftables"]
        .as_array()
        .ok_or("missing nftables array")?
        .iter()
        .filter_map(|entry| entry.get("counter"))
        .find(|counter| counter["name"] == name)
        .ok_or("missing named wire counter")?;
    Ok(Wire {
        packets: counter["packets"].as_u64().ok_or("missing packet count")?,
        bytes: counter["bytes"].as_u64().ok_or("missing byte count")?,
    })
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
        command("nft", &["add", "chain", "inet", TABLE, "faults"])?;
        for protocol in ["udp", "tcp"] {
            let name = format!("wire_{protocol}");
            command("nft", &["add", "counter", "inet", TABLE, &name])?;
            command(
                "nft",
                &[
                    "add", "rule", "inet", TABLE, "output", "meta", "l4proto", protocol, "counter",
                    "name", &name,
                ],
            )?;
        }
        command(
            "nft",
            &["add", "rule", "inet", TABLE, "output", "jump", "faults"],
        )?;
        Ok(firewall)
    }

    fn block_udp(&self, fault: &str, ports: &[u16]) -> Result<()> {
        let mut args = vec![
            "add", "rule", "inet", TABLE, "faults", "meta", "l4proto", "udp",
        ];
        let port_set = format!(
            "{{ {} }}",
            ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        if fault != "all-udp" {
            if ports.is_empty() {
                return Err("endpoint has no bound UDP ports".into());
            }
            args.extend(["udp", "sport", port_set.as_str()]);
        }
        args.extend(["counter", "drop"]);
        command("nft", &args)?;
        if fault == "all-udp" {
            println!("fault={fault} blocked_source_ports=all relay_tcp=unaffected");
        } else {
            println!("fault={fault} blocked_source_ports={ports:?} relay_tcp=unaffected");
        }
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        // Preserve the independent wire counters across fault/restoration.
        command("nft", &["flush", "chain", "inet", TABLE, "faults"])?;
        Ok(())
    }

    fn wire(&self) -> Result<WireSnapshot> {
        let started = Instant::now();
        let output = command("nft", &["-j", "list", "table", "inet", TABLE])?;
        let finished = Instant::now();
        WireSnapshot::from_nft(&serde_json::from_str(&output)?, started, finished)
    }

    fn dropped_packets(&self) -> Result<u64> {
        let rules = command("nft", &["list", "chain", "inet", TABLE, "faults"])?;
        let mut words = rules
            .split_whitespace()
            .skip_while(|word| *word != "packets");
        words.next();
        let count: u64 = words.next().ok_or("missing UDP drop counter")?.parse()?;
        if count == 0 {
            return Err("UDP fault did not drop any packets".into());
        }
        Ok(count)
    }
}
impl Drop for Firewall {
    fn drop(&mut self) {
        let _ = command("nft", &["delete", "table", "inet", TABLE]);
    }
}

pub(super) async fn measure(
    workload: Workload,
    sustained: bool,
    options: RouteOptions,
) -> Result<()> {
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
        for fast in [false, true]
            .into_iter()
            .filter(|fast| options.fast.is_none_or(|only| only == *fast))
        {
            for notified in [false, true]
                .into_iter()
                .filter(|notified| options.notified.is_none_or(|only| only == *notified))
            {
                case(
                    &url, &firewall, workload, fast, notified, sustained, options,
                )
                .await?;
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

async fn case(
    url: &RelayUrl,
    firewall: &Firewall,
    workload: Workload,
    fast: bool,
    notified: bool,
    sustained: bool,
    options: RouteOptions,
) -> Result<()> {
    println!(
        "case={} fast_failover={fast} sustained={sustained} fault={} rounds={} recovery_window_ms={}",
        if notified { "notified" } else { "silent" },
        options.fault,
        options.rounds,
        workload.recovery_window.as_millis()
    );
    let key = SecretKey::generate();
    let observer_key = SecretKey::generate();
    let endpoint = bind(SecretKey::generate(), url, fast).await?;
    let host = std::sync::Arc::new(Host::new(vec![launch()])?);
    let shared = tempfile::tempdir()?;
    let server = Server::on_shared_endpoint(
        endpoint.clone(),
        host.clone(),
        [
            (key.public(), Access::ALL),
            (
                observer_key.public(),
                Access {
                    write: false,
                    history: true,
                    files: false,
                },
            ),
        ]
        .into(),
        Some(Files::new(shared.path().to_owned(), (CHUNK * 3) as u64)?),
    )?;
    let result = async {
        let client_endpoint = bind(key, url, fast).await?;
        let observer_endpoint = match bind(observer_key, url, fast).await {
            Ok(endpoint) => endpoint,
            Err(error) => {
                client_endpoint.close().await;
                return Err(error);
            }
        };
        let result = async {
            let addr = iroh::EndpointAddr::from(server.addr().id).with_relay_url(url.clone());
            let client = Client::connect_on(client_endpoint.clone(), addr.clone()).await?;
            let result = async {
                let observer = Client::connect_on(observer_endpoint.clone(), addr).await?;
                let mut ports = if options.fault == "server-send" {
                    endpoint.bound_sockets()
                } else {
                    client_endpoint.bound_sockets()
                }
                .into_iter()
                .map(|address| address.port())
                .collect::<Vec<_>>();
                ports.sort_unstable();
                ports.dedup();
                let result = exercise(
                    &server, &host, &client, &observer, firewall, workload, notified, sustained,
                    options, &ports,
                )
                .await;
                observer.close().await;
                result
            }
            .await;
            client.close().await;
            result
        }
        .await;
        client_endpoint.close().await;
        observer_endpoint.close().await;
        result
    }
    .await;
    let restored = firewall.restore();
    server.shutdown().await;
    endpoint.close().await;
    result?;
    restored
}

async fn idle(client: &Client, firewall: &Firewall, duration: Duration, label: &str) -> Result<()> {
    let before = firewall.wire()?;
    // This timer defines the idle pause. No application requests run between the snapshots.
    tokio::time::sleep(duration).await;
    let measurement = firewall.wire()?.since(before)?;
    println!(
        "phase={label} idle_elapsed_us={} idle_udp_packets={} idle_udp_ip_bytes={} idle_tcp_packets={} idle_tcp_ip_bytes={} idle_ip_bytes_per_s={:.2} accounting=namespace_output_including_probes_and_relay_tcp application_requests=0",
        measurement.elapsed.as_micros(),
        measurement.udp.packets,
        measurement.udp.bytes,
        measurement.tcp.packets,
        measurement.tcp.bytes,
        measurement.bytes_per_second()
    );
    if !client
        .paths()
        .await?
        .iter()
        .any(|path| path.direct && path.selected)
    {
        return Err("healthy idle lost the direct path".into());
    }
    Ok(())
}

async fn exercise(
    server: &Server,
    host: &Host,
    client: &Client,
    observer: &Client,
    firewall: &Firewall,
    workload: Workload,
    notified: bool,
    sustained: bool,
    options: RouteOptions,
    ports: &[u16],
) -> Result<()> {
    let mut cursor = attach(client).await?;
    let session = cursor.session;
    observer.call(Request::Attach { session }).await?;
    if !matches!(
        observer.call(Request::Claim).await,
        Err(terminal_engine_remote::Error::Denied)
    ) {
        return Err("read-only observer acquired writer authority".into());
    }
    let mut events = client.path_events().await?;
    if !client
        .paths()
        .await?
        .iter()
        .any(|path| path.direct && path.selected)
    {
        tokio::time::timeout(Duration::from_secs(8), selected(&mut events, true)).await??;
    }
    let active = server.active();
    let writer = active
        .iter()
        .find(|active| active.peer == client.id())
        .ok_or("writer connection missing")?;
    let generation = client.generation();
    assert_eq!(host.writer(session).await?, Some(writer.id));
    latency(client, &mut cursor, workload.samples, "direct_before_fault").await?;
    idle(client, firewall, workload.idle_window, "direct_idle").await?;
    for round in 1..=options.rounds {
        let before = echo(client, &mut cursor, 1).await?;
        receipt(client, before).await?;
        println!("transition={round} fast_comparison=owner_endpoint_policy_unchanged");
        let mut events = client.path_events().await?;
        let restored = if sustained {
            let mut replica = Replica::new();
            replica.sync(observer).await?;
            let mut observer_cursor = replica.cursor().ok_or("observer cursor missing")?;
            sustained_migration(
                client,
                observer,
                firewall,
                workload,
                notified,
                options.fault,
                ports,
                round,
                &mut cursor,
                &mut observer_cursor,
                &mut events,
            )
            .await?
        } else {
            single_migration(
                client,
                firewall,
                workload,
                notified,
                options.fault,
                ports,
                &mut cursor,
                &mut events,
            )
            .await?
        };
        let after = server.active();
        assert_eq!(after.len(), active.len());
        for connection in &active {
            assert!(after.iter().any(|next| next.id == connection.id
                && next.peer == connection.peer
                && next.session == connection.session));
        }
        assert_eq!(client.generation(), generation);
        assert_eq!(client.lifecycle(), Lifecycle::Connected);
        assert_eq!(host.writer(session).await?, Some(writer.id));
        // Sustained runs validate each frame's receipt as it arrives. A long
        // restoration window can outlive the server's bounded receipt history.
        if !sustained {
            receipt(client, before).await?;
        }
        println!(
            "transition={round} same_connection=true same_writer=true receipt_ranges_unchanged=true exact_echo_bytes=true no_input_replay=true direct_restored={restored}"
        );
        if restored {
            latency(client, &mut cursor, workload.samples, "direct_recovered").await?;
            idle(
                client,
                firewall,
                workload.idle_window,
                "restored_direct_idle",
            )
            .await?;
        } else if round < options.rounds {
            return Err(format!("cannot start transition {}: direct restoration was not observed; increase --restore-secs", round + 1).into());
        }
    }
    Ok(())
}

async fn single_migration(
    client: &Client,
    firewall: &Firewall,
    workload: Workload,
    notified: bool,
    fault_kind: &str,
    ports: &[u16],
    cursor: &mut Cursor,
    events: &mut PathEventStream,
) -> Result<bool> {
    firewall.block_udp(fault_kind, ports)?;
    if !client
        .paths()
        .await?
        .iter()
        .any(|path| path.direct && path.selected)
    {
        return Err("direct was not selected when the fault started".into());
    }
    let fault = Instant::now();
    let ((evidence, echo_us), selection_us) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::try_join!(biased;
            async {
                let evidence = echo(client, cursor, 1).await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>((evidence, fault.elapsed().as_micros()))
            },
            async {
                if notified { client.network_change().await?; }
                selected(events, false).await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(fault.elapsed().as_micros())
            },
        )
    }).await??;
    receipt(client, evidence).await?;
    println!(
        "fallback_selected_us={selection_us} fault_echo_us={echo_us} udp_dropped_packets={}",
        firewall.dropped_packets()?
    );
    latency(client, cursor, workload.samples, "relay_after_fault").await?;
    let recovery = Instant::now();
    firewall.restore()?;
    let (echo_us, direct_us) = tokio::try_join!(
        async {
            let evidence = echo(client, cursor, 1).await?;
            let elapsed = recovery.elapsed().as_micros();
            receipt(client, evidence).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(elapsed)
        },
        restoration(client, events, notified, workload.recovery_window, recovery),
    )?;
    print_restoration(echo_us, direct_us, workload);
    Ok(direct_us.is_some())
}

async fn restoration(
    client: &Client,
    events: &mut PathEventStream,
    notified: bool,
    window: Duration,
    start: Instant,
) -> Result<Option<u128>> {
    if notified {
        client.network_change().await?;
    }
    match tokio::time::timeout(window, selected(events, true)).await {
        Ok(result) => {
            result?;
            Ok(Some(start.elapsed().as_micros()))
        }
        Err(_) => Ok(None),
    }
}

fn print_restoration(echo_us: u128, direct_us: Option<u128>, workload: Workload) {
    println!(
        "recovery_echo_us={echo_us} direct_recovery_us={} observation_window_ms={}",
        direct_us
            .map(|value| value.to_string())
            .unwrap_or_else(|| "not_observed".into()),
        workload.recovery_window.as_millis()
    );
}

async fn sustained_migration(
    client: &Client,
    observer: &Client,
    firewall: &Firewall,
    workload: Workload,
    notified: bool,
    fault_kind: &str,
    ports: &[u16],
    round: usize,
    cursor: &mut Cursor,
    observer_cursor: &mut Cursor,
    events: &mut PathEventStream,
) -> Result<bool> {
    let (phase, phases) = tokio::sync::watch::channel(traffic::Phase::Direct);
    let (progress, mut observed) = tokio::sync::watch::channel(traffic::Progress::default());
    let (transfer, mut transferred) = tokio::sync::watch::channel(0u8);
    let migration = async {
        observed.wait_for(|value| value.frames >= 4).await?;
        transferred.wait_for(|stage| *stage >= 1).await?;
        firewall.block_udp(fault_kind, ports)?;
        let fault = Instant::now();
        phase.send_replace(traffic::Phase::Fault(fault));
        let selection_us = tokio::time::timeout(Duration::from_secs(10), async {
            if notified {
                client.network_change().await?;
            }
            selected(events, false).await?;
            let elapsed = fault.elapsed().as_micros();
            observed
                .wait_for(|value| value.fault_frames >= workload.samples)
                .await?;
            transferred.wait_for(|stage| *stage >= 2).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(elapsed)
        })
        .await??;
        println!(
            "fallback_selected_us={selection_us} fault_echo_us={} udp_dropped_packets={}",
            observed
                .borrow()
                .fault_echo_us
                .ok_or("missing fault frame")?,
            firewall.dropped_packets()?
        );
        let recovery = Instant::now();
        firewall.restore()?;
        phase.send_replace(traffic::Phase::Recovery(recovery));
        let direct_us =
            restoration(client, events, notified, workload.recovery_window, recovery).await?;
        tokio::time::timeout(Duration::from_secs(10), async {
            observed
                .wait_for(|value| value.recovery_frames >= workload.samples)
                .await?;
            transferred.wait_for(|stage| *stage >= 3).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await??;
        print_restoration(
            observed
                .borrow()
                .recovery_echo_us
                .ok_or("missing recovery frame")?,
            direct_us,
            workload,
        );
        phase.send_replace(traffic::Phase::Stop);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(direct_us.is_some())
    };
    let (_, _, restored) = tokio::try_join!(
        traffic::run(
            client,
            observer,
            cursor,
            observer_cursor,
            workload.chunk_bytes,
            phases.clone(),
            progress
        ),
        staged_transfer(client, round, phases, transfer),
        migration,
    )?;
    Ok(restored)
}

async fn staged_transfer(
    client: &Client,
    round: usize,
    mut phase: tokio::sync::watch::Receiver<traffic::Phase>,
    progress: tokio::sync::watch::Sender<u8>,
) -> Result<()> {
    let name = format!("transition-{round}");
    let bytes = (0..CHUNK * 2 + 31)
        .map(|offset| (offset % 251) as u8)
        .collect::<Vec<_>>();
    let start = Instant::now();
    for (index, chunk) in bytes.chunks(CHUNK).enumerate() {
        if index == 1 {
            phase
                .wait_for(|phase| matches!(phase, traffic::Phase::Fault(_)))
                .await?;
        }
        if index == 2 {
            phase
                .wait_for(|phase| matches!(phase, traffic::Phase::Recovery(_)))
                .await?;
        }
        let offset = index * CHUNK;
        let next = offset + chunk.len();
        let response = client
            .call(Request::Upload {
                name: name.clone(),
                offset: offset as u64,
                bytes: chunk.to_vec(),
                finish: next == bytes.len(),
            })
            .await?;
        if !matches!(response, Response::Uploaded { offset } if offset == next as u64) {
            return Err("invalid staged transfer acknowledgement".into());
        }
        if index < 2 {
            progress.send_replace((index + 1) as u8);
        }
    }
    let directory = tempfile::tempdir()?;
    let destination = directory.path().join("download");
    client.download(&name, &destination).await?;
    if std::fs::read(destination)? != bytes {
        return Err("transition transfer changed bytes".into());
    }
    progress.send_replace(3);
    println!(
        "transfer_bytes={} transfer_elapsed_us={} transfer_spans=direct,fault,recovery byte_exact=true",
        bytes.len(),
        start.elapsed().as_micros()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_snapshots_align_both_protocols_and_include_command_time() {
        let before = serde_json::json!({"nftables": [
            {"metainfo": {}},
            {"counter": {"name": "wire_tcp", "packets": 4, "bytes": 300}},
            {"counter": {"name": "wire_udp", "packets": 9, "bytes": 4294967400u64}}
        ]});
        let after = serde_json::json!({"nftables": [
            {"counter": {"name": "unrelated", "packets": 100, "bytes": 9999}},
            {"counter": {"name": "wire_udp", "packets": 12, "bytes": 4294968000u64}},
            {"counter": {"name": "wire_tcp", "packets": 6, "bytes": 700}}
        ]});
        let start = Instant::now();
        let before =
            WireSnapshot::from_nft(&before, start, start + Duration::from_millis(200)).unwrap();
        // The pause is one second, but unequal command times make the sampled interval 1.4s.
        let after = WireSnapshot::from_nft(
            &after,
            start + Duration::from_millis(1200),
            start + Duration::from_millis(1800),
        )
        .unwrap();
        let measurement = after.since(before).unwrap();
        assert_eq!(measurement.elapsed, Duration::from_millis(1400));
        assert_eq!(
            measurement.udp,
            Wire {
                packets: 3,
                bytes: 600
            }
        );
        assert_eq!(
            measurement.tcp,
            Wire {
                packets: 2,
                bytes: 400
            }
        );
        assert!((measurement.bytes_per_second() - 1000.0 / 1.4).abs() < 1e-9);
    }

    #[test]
    fn idle_snapshot_requires_complete_unsigned_counters() {
        let now = Instant::now();
        for value in [
            serde_json::json!({}),
            serde_json::json!({"nftables": [
                {"counter": {"name": "wire_udp", "packets": 1, "bytes": 4}}
            ]}),
            serde_json::json!({"nftables": [
                {"counter": {"name": "wire_udp", "packets": 1, "bytes": 4}},
                {"counter": {"name": "wire_tcp", "bytes": 4}}
            ]}),
            serde_json::json!({"nftables": [
                {"counter": {"name": "wire_udp", "packets": 1, "bytes": 4}},
                {"counter": {"name": "wire_tcp", "packets": 1, "bytes": -1}}
            ]}),
        ] {
            assert!(WireSnapshot::from_nft(&value, now, now).is_err());
        }
    }

    #[test]
    fn idle_measurement_rejects_nonpositive_time_and_counter_resets() {
        let start = Instant::now();
        let counts = Wire {
            packets: 3,
            bytes: 8,
        };
        let snapshot = |sampled_at, udp, tcp| WireSnapshot {
            sampled_at,
            udp,
            tcp,
        };
        for sampled_at in [start, start - Duration::from_millis(1)] {
            assert!(
                snapshot(sampled_at, counts, counts)
                    .since(snapshot(start, counts, counts))
                    .is_err()
            );
        }
        for reset in [
            Wire {
                packets: 2,
                bytes: 8,
            },
            Wire {
                packets: 3,
                bytes: 7,
            },
        ] {
            for (udp, tcp) in [(reset, counts), (counts, reset)] {
                assert!(
                    snapshot(start + Duration::from_secs(1), udp, tcp)
                        .since(snapshot(start, counts, counts))
                        .is_err()
                );
            }
        }
        let idle = snapshot(start + Duration::from_secs(1), counts, counts)
            .since(snapshot(start, counts, counts))
            .unwrap();
        assert_eq!(idle.udp, Wire::default());
        assert_eq!(idle.tcp, Wire::default());
        assert_eq!(idle.bytes_per_second(), 0.0);
    }

    #[test]
    fn idle_rate_does_not_overflow_combined_byte_counts() {
        let start = Instant::now();
        let measurement = WireSnapshot {
            sampled_at: start + Duration::from_secs(2),
            udp: Wire {
                packets: 1,
                bytes: u64::MAX,
            },
            tcp: Wire {
                packets: 1,
                bytes: u64::MAX,
            },
        }
        .since(WireSnapshot {
            sampled_at: start,
            udp: Wire::default(),
            tcp: Wire::default(),
        })
        .unwrap();
        assert_eq!(measurement.bytes_per_second(), u64::MAX as f64);
    }
}
