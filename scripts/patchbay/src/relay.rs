//! Real local-relay failover in bootstrap's private, route-free namespace.

use std::{
    net::Ipv4Addr,
    process::Command,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use futures_util::StreamExt;
use iroh::{
    Endpoint, EndpointAddr, Watcher,
    endpoint::{PathEvent, PathEventStream},
};
use terminal_engine_remote::{
    Access, Active, Client, Host, Lifecycle, Network, RelayUrl, Replica, Request, Response,
    SecretKey, Server, Uuid,
};
use tokio::time::timeout;

use super::topology::{expect_output, input, launch};

const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
const CASE_DEADLINE: Duration = Duration::from_secs(75);
const TABLE: &str = "terminal_engine_relay_lab";

fn command(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("running {program}"))?;
    ensure!(
        output.status.success(),
        "{program}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// Namespace destruction is the final cleanup barrier, including on failure.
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

    fn drop_udp(&self) -> Result<()> {
        // All IPv4 and IPv6 UDP is blocked, not just a known direct address.
        // The temporary relay uses loopback TCP and remains reachable.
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

    fn evidence(&self) -> Result<()> {
        let rules = command("nft", &["list", "chain", "inet", TABLE, "output"])?;
        let mut words = rules
            .split_whitespace()
            .skip_while(|word| *word != "packets");
        words.next();
        ensure!(
            words
                .next()
                .and_then(|word| word.parse::<u64>().ok())
                .is_some_and(|packets| packets > 0),
            "UDP blackhole did not drop any packets: {rules}"
        );
        println!("UDP_DROP_COUNTER {rules}");
        Ok(())
    }
}

impl Drop for Firewall {
    fn drop(&mut self) {
        let _ = command("nft", &["delete", "table", "inet", TABLE]);
    }
}

pub async fn run(multiple_only: bool) -> Result<()> {
    // main calls topology::bootstrap before creating the runtime. The outer
    // network namespace has no physical interfaces, upstream links, or routes.
    command("ip", &["link", "set", "lo", "up"])?;
    ensure!(
        command("ip", &["route", "show", "table", "all"])?
            .lines()
            .all(|line| line.contains("dev lo")),
        "non-loopback IPv4 route in relay namespace"
    );
    ensure!(
        command("ip", &["-6", "route", "show", "table", "all"])?
            .lines()
            .all(|line| line.contains("dev lo")),
        "non-loopback IPv6 route in relay namespace"
    );
    println!(
        "ISOLATION netns={} interfaces={}",
        std::fs::read_link("/proc/self/ns/net")?.display(),
        command("ip", &["-brief", "link"])?
    );
    let firewall = Firewall::new()?;
    if multiple_only {
        return timeout(Duration::from_secs(30), multiple(&firewall))
            .await
            .context("30-second multiple-relay case deadline")?;
    }
    let (relay, url) = local_relay().await?;
    println!("TEMPORARY_RELAY {url}");
    let result = async {
        for notified in [false, true] {
            timeout(CASE_DEADLINE, case(url.clone(), &firewall, notified))
                .await
                .context("75-second relay case deadline")??;
        }
        timeout(Duration::from_secs(30), multiple(&firewall))
            .await
            .context("30-second multiple-relay case deadline")??;
        Ok(())
    }
    .await;
    relay.shutdown().await?;
    result
}

async fn selected(client: &Client, direct: bool) -> Result<()> {
    // Subscribe before inspecting to avoid losing the change between them.
    let mut events = client.path_events().await?;
    loop {
        let paths = client.paths().await?;
        if paths
            .iter()
            .any(|path| path.selected && path.direct == direct)
        {
            println!(
                "SELECTED {} {paths:?}",
                if direct { "direct" } else { "relay" }
            );
            return Ok(());
        }
        println!(
            "PATH_EVENT {:?}",
            events.next().await.context("path event stream ended")?
        );
    }
}

async fn event_selected(events: &mut PathEventStream, direct: bool) -> Result<()> {
    // Unlike paths(), this native stream does not borrow the Client request
    // mutex while the immediate Input is in flight during the blackhole.
    while let Some(event) = events.next().await {
        println!("PATH_EVENT {event:?}");
        if matches!(event, PathEvent::Selected { remote_addr, .. } if remote_addr.is_ip() == direct)
        {
            return Ok(());
        }
    }
    bail!("path event stream ended before selection")
}

async fn same_connection(
    server: &Server,
    client: &Client,
    before: &Active,
    generation: u64,
) -> Result<()> {
    let active = server.active();
    ensure!(
        active.len() == 1
            && active[0].id == before.id
            && active[0].session == before.session
            && active[0].peer == before.peer,
        "authenticated connection or attachment changed: {active:?}"
    );
    ensure!(
        client.lifecycle() == Lifecycle::Connected,
        "client disconnected"
    );
    ensure!(
        client.diagnostics().await["generation"].as_u64() == Some(generation),
        "client reconnected"
    );
    println!(
        "SAME_CONNECTION id={} generation={generation} session={:?}",
        before.id, before.session
    );
    Ok(())
}

async fn case(url: RelayUrl, firewall: &Firewall, notified: bool) -> Result<()> {
    let label = if notified { "notified" } else { "silent" };
    println!("CASE relay-{label}");
    let key = SecretKey::generate();
    let server = Server::bind(
        Network {
            secret: SecretKey::generate(),
            relays: vec![url.clone()],
        },
        Host::new(vec![launch()])?,
        [(key.public(), Access::ALL)].into(),
        None,
    )
    .await?;
    let result = async {
        let client = Client::connect(
            Network {
                secret: key,
                relays: vec![url.clone()],
            },
            server.addr().with_relay_url(url),
        )
        .await?;
        let result = exercise(&server, &client, firewall, notified).await;
        client.close().await;
        result
    }
    .await;
    // Restore even when an assertion fails, then stop the host.
    let restored = firewall.restore();
    server.shutdown().await;
    result?;
    restored?;
    println!(
        "PASS relay-{label}: immediate Input before relay selection, under 10s, exact PTY count, same connection/generation, no reclaim, direct restored"
    );
    Ok(())
}

async fn exercise(
    server: &Server,
    client: &Client,
    firewall: &Firewall,
    notified: bool,
) -> Result<()> {
    let Response::Sessions(sessions) = client.call(Request::List).await? else {
        bail!("expected session list")
    };
    ensure!(sessions.len() == 1, "expected one genuine PTY");
    ensure!(
        matches!(client.call(Request::Attach { session: sessions[0] }).await?,
        Response::Attached(session) if session == sessions[0]),
        "attachment failed"
    );
    ensure!(
        matches!(client.call(Request::Claim).await?, Response::Ok),
        "writer claim failed"
    );
    selected(client, true).await?;
    let active = server.active();
    ensure!(active.len() == 1, "expected one authenticated connection");
    let before = &active[0];
    let generation = client.diagnostics().await["generation"]
        .as_u64()
        .context("client generation")?;
    let mut replica = Replica::new();
    replica.sync(client).await?;
    expect_output(&mut replica, client, "READY").await?;
    input(client, Uuid::new_v4(), b"write\n").await?;
    expect_output(&mut replica, client, "W=1").await?;
    let mut events = client.path_events().await?;
    // Deliberate healthy idle, longer than the 6-second direct path timeout:
    // only transport keepalives can keep the established path alive.
    let idle_start = Instant::now();
    let idle = tokio::time::sleep(Duration::from_secs(7));
    tokio::pin!(idle);
    loop {
        tokio::select! {
            _ = &mut idle => break,
            event = events.next() => {
                let event = event.context("path event stream ended during healthy idle")?;
                println!("IDLE_PATH_EVENT {event:?}");
                ensure!(!matches!(event, PathEvent::Selected { remote_addr, .. } if !remote_addr.is_ip()),
                    "healthy idle switched away from direct");
            }
        }
    }
    ensure!(
        client
            .paths()
            .await?
            .iter()
            .any(|path| path.selected && path.direct),
        "healthy idle lost the direct path"
    );
    same_connection(server, client, before, generation).await?;
    println!(
        "HEALTHY_IDLE elapsed_ms={} direct still selected",
        idle_start.elapsed().as_millis()
    );
    firewall.drop_udp()?;
    let start = Instant::now();
    ensure!(
        client
            .paths()
            .await?
            .iter()
            .any(|path| path.selected && path.direct),
        "direct path was not selected when the immediate Input started"
    );
    println!("FAULT all namespace UDP dropped; issuing Input before relay selection");
    // Poll Input first. Do not wait for notification, relay selection, or the
    // old 15-second native timeout before submitting this mutation.
    timeout(REQUEST_DEADLINE, async {
        tokio::try_join!(biased;
            input(client, Uuid::new_v4(), b"write\n"),
            async {
                if notified {
                    client.network_change().await?;
                    println!("NETWORK_CHANGE notified through Client API");
                }
                event_selected(&mut events, false).await
            },
        )?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("immediate Input/relay selection exceeded 10 seconds")??;
    ensure!(
        start.elapsed() < REQUEST_DEADLINE,
        "immediate Input missed its 10-second deadline"
    );
    println!("FALLBACK elapsed_ms={}", start.elapsed().as_millis());
    selected(client, false).await?;
    expect_output(&mut replica, client, "W=2").await?;
    // The shell increments only for 'write', with echo disabled. A later report
    // detects duplicate delivery even if the screen still contains W=2.
    input(client, Uuid::new_v4(), b"report\n").await?;
    expect_output(&mut replica, client, "REPORT=2").await?;
    println!("PTY_OUTPUT W=2 REPORT=2");
    same_connection(server, client, before, generation).await?;
    firewall.evidence()?;
    let recovery = Instant::now();
    firewall.restore()?;
    // With loopback only, Iroh's native 60-second upgrade check drives
    // recovery. Do not force a path or change topology to shorten this soak.
    if notified {
        client.network_change().await?;
    }
    println!("RECOVERY UDP restored; notified={notified}; awaiting native direct upgrade");
    tokio::try_join!(
        async {
            input(client, Uuid::new_v4(), b"write\n").await?;
            println!("RECOVERY Input accepted");
            Ok::<_, anyhow::Error>(())
        },
        event_selected(&mut events, true),
    )?;
    selected(client, true).await?;
    println!("RECOVERY elapsed_ms={}", recovery.elapsed().as_millis());
    expect_output(&mut replica, client, "W=3").await?;
    input(client, Uuid::new_v4(), b"report\n").await?;
    expect_output(&mut replica, client, "REPORT=3").await?;
    println!("PTY_OUTPUT W=3 REPORT=3");
    same_connection(server, client, before, generation).await?;
    Ok(())
}

async fn local_relay() -> Result<(iroh_relay::server::Server, RelayUrl)> {
    let mut config = iroh_relay::server::ServerConfig::default();
    config.relay = Some(iroh_relay::server::RelayConfig::new((
        Ipv4Addr::LOCALHOST,
        0,
    )));
    let relay = iroh_relay::server::Server::spawn(config).await?;
    let url = format!(
        "http://{}",
        relay.http_addr().context("local relay address")?
    )
    .parse()?;
    Ok((relay, url))
}

async fn registered_relay(endpoint: &Endpoint, available: &[RelayUrl]) -> Result<RelayUrl> {
    // Subscribe before checking both native advertisement and registration.
    let mut addresses = endpoint.watch_addr();
    let mut statuses = endpoint.home_relay_status();
    loop {
        let address = addresses.get();
        let status = statuses.get();
        if let Some(url) = address
            .relay_urls()
            .find(|url| {
                available.contains(url)
                    && status
                        .iter()
                        .any(|state| state.url() == *url && state.is_connected())
            })
            .cloned()
        {
            println!("REGISTERED_RELAY");
            return Ok(url);
        }
        tokio::select! {
            update = addresses.updated() => { update?; },
            update = statuses.updated() => { update?; },
        }
    }
}

async fn multiple(firewall: &Firewall) -> Result<()> {
    println!(
        "CASE multiple-relay: failed-home recovery and explicit client reconnect, not seamless live migration"
    );
    firewall.restore()?;
    firewall.drop_udp()?;
    let mut relays = Vec::new();
    let mut urls = Vec::new();
    for _ in 0..3 {
        let (server, url) = local_relay().await?;
        relays.push(Some(server));
        urls.push(url);
    }
    let result = multiple_case(firewall, &mut relays, &urls).await;
    let restored = firewall.restore();
    // Every server is owned by this namespace and this case.
    for relay in relays.into_iter().flatten() {
        relay.shutdown().await?;
    }
    result?;
    restored?;
    println!(
        "PASS multiple-relay: stopped candidate skipped, two failed homes explicitly withdrawn after observed failure, same PTY/attachment, no automatic Claim or input replay"
    );
    Ok(())
}

async fn multiple_case(
    firewall: &Firewall,
    relays: &mut [Option<iroh_relay::server::Server>],
    urls: &[RelayUrl],
) -> Result<()> {
    let key = SecretKey::generate();
    let endpoint = Network {
        secret: SecretKey::generate(),
        relays: urls.to_vec(),
    }
    .bind()
    .await?;
    // Retain the endpoint to observe home registrations without polling.
    // No pairing ALPN is enabled by Network::bind.
    let (pair, _incoming) = tokio::sync::mpsc::channel(1);
    let server = Server::on_endpoint(
        endpoint.clone(),
        Host::new(vec![launch()])?,
        [(
            key.public(),
            terminal_engine_remote::device::Grant {
                access: Access::ALL,
                session: None,
                expires: None,
            },
        )]
        .into(),
        None,
        pair,
    );
    let result = async {
        let mut available = urls.to_vec();
        let mut home = registered_relay(&endpoint, &available).await?;
        // A stopped local relay gives the first candidate a real connection
        // refusal. Keep its URL configured so policy does not reject it first.
        let (stopped, unavailable) = local_relay().await?;
        stopped.shutdown().await?;
        let mut client_relays = urls.to_vec();
        client_relays.push(unavailable.clone());
        let client = Client::connect_candidates(
            Network { secret: key, relays: client_relays },
            vec![
                EndpointAddr::new(endpoint.id()).with_relay_url(unavailable),
                EndpointAddr::new(endpoint.id()).with_relay_url(home.clone()),
            ],
        )
        .await?;
        let result = async {
            selected(&client, false).await?;
            let Response::Sessions(sessions) = client.call(Request::List).await? else {
                bail!("expected session list")
            };
            ensure!(sessions.len() == 1, "expected one genuine PTY");
            let session = sessions[0];
            ensure!(
                matches!(client.call(Request::Attach { session }).await?, Response::Attached(id) if id == session),
                "attachment failed"
            );
            ensure!(matches!(client.call(Request::Claim).await?, Response::Ok), "claim failed");
            let mut replica = Replica::new();
            replica.sync(&client).await?;
            expect_output(&mut replica, &client, "READY").await?;
            let seed = Uuid::new_v4();
            input(&client, seed, b"write\n").await?;
            expect_output(&mut replica, &client, "W=1").await?;
            for count in 2..=3 {
                let failed = urls.iter().position(|url| *url == home).context("registered relay is not owned")?;
                println!("RELAY_FAILURE candidate={failed}");
                relays[failed].take().context("relay already stopped")?.shutdown().await?;
                available.retain(|url| *url != home);
                // The owner waits for an actual Iroh failure before changing
                // the endpoint's shared map. No automatic task can overwrite
                // later owner changes or silently disable a relay.
                let mut status = endpoint.home_relay_status();
                loop {
                    if status.get().iter().any(|state| state.url() == &home && state.last_error().is_some()) {
                        break;
                    }
                    status.updated().await?;
                }
                let _withdrawn = server.withdraw_failed_relay(&home).await?;
                home = registered_relay(&endpoint, &available).await?;
                let generation = client.diagnostics().await["generation"].as_u64().context("generation")?;
                client.disconnect().await;
                client.reconnect_via(EndpointAddr::new(endpoint.id()).with_relay_url(home.clone())).await?;
                ensure!(
                    client.diagnostics().await["generation"].as_u64().is_some_and(|next| next > generation),
                    "candidate failover did not establish a new generation"
                );
                // Saved attachment must survive, but writer authority must not.
                replica.sync(&client).await?;
                ensure!(
                    matches!(client.call(Request::Input { id: Uuid::new_v4(), bytes: b"write\n".to_vec() }).await,
                        Err(terminal_engine_remote::Error::Remote(_))),
                    "relay reconnect restored writer authority"
                );
                ensure!(
                    server.active().iter().any(|active| active.peer == client.id() && active.session == Some(session)),
                    "relay failover lost the original attachment"
                );
                ensure!(matches!(client.call(Request::Claim).await?, Response::Ok), "explicit reclaim failed");
                // An explicit retry of the original accepted input must not
                // execute again after either relay transition.
                input(&client, seed, b"write\n").await?;
                input(&client, Uuid::new_v4(), b"write\n").await?;
                input(&client, Uuid::new_v4(), b"report\n").await?;
                expect_output(&mut replica, &client, &format!("REPORT={count}")).await?;
                selected(&client, false).await?;
                println!("RELAY_RECOVERED REPORT={count}");
            }
            firewall.evidence()?;
            Ok(())
        }.await;
        client.close().await;
        result
    }.await;
    server.shutdown().await;
    result
}
