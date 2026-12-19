//! Opt-in QUIC/PTY acceptance between two machines that you control.
//!
//! This example never chooses a public service or generates network faults.
//! Patchbay's isolated delay/loss/shaping cases are separate simulations.
//! A non-loopback address alone does not prove that traffic crossed a WAN.
//!
//! Generate a dedicated key on each machine (no network access):
//! `cargo run -p terminal-engine-remote --features device --example wan_pair -- key /private/wan.key`
//!
//! Exchange the printed public IDs through your trusted channel. Create one
//! JSON configuration per machine, with exactly these fields:
//! `{"key":"/private/wan.key","peer":"OTHER_PUBLIC_ID","relays":[],"seconds":60,"target":null}`.
//! Start the host with explicit consent:
//! `cargo run -p terminal-engine-remote --features device --example wan_pair -- --authorized-pair host host.json`
//!
//! Copy the host's `TARGET` JSON into the client's `target` field. Keep only
//! direct addresses reachable through your authorized network. If you need a
//! relay, configure only relays you control on both machines; URLs must use
//! HTTPS and literal IP addresses. The host waits for an actual registration.
//! The client rejects target relay URLs absent from its configuration.
//! Start the client with the same consent flag and `client client.json`.
//! Optionally set `"roam":true` on the client with a controlled relay on both
//! ends. The operator must arrange direct loss and restoration when prompted.
//! A selected-path sample alone does not prove physical interface changes.
//!
//! The host permits only the pinned peer, serves one disposable counting PTY,
//! exposes no file root or pairing ALPN, and serves for at most 300 seconds. The
//! client checks exact input counts, deduplication, saved attachment, explicit
//! writer reclaim, and reports PTY round-trip latency and selected path kinds.
//! Both sides use engine APIs; neither publishes addresses, enables public
//! lookup, accepts arbitrary shell commands, or changes a system interface.
//! Trust the pinned peer: native QUIC can learn its additional direct routes.
//! Do not use a production host or an existing terminal session as the target.
//!
//! Physical WAN prerequisites: two disposable machines on separate authorized
//! networks, explicit approval from both network owners, compatible builds,
//! reachable UDP routes or a controlled HTTPS relay, and a trusted key exchange.
//! Record the network topology and selected paths with the result. A local NAT
//! namespace, loopback pair, or tailnet address cannot establish physical WAN
//! coverage. Route changes and packet loss require separate operator approval;
//! this example never changes firewall rules, interfaces, or relay policy.

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use iroh::Watcher;
use serde::Deserialize;
use terminal_engine_remote::{
    Access, Client, EndpointAddr, EndpointId, Host, InputStatus, Launch, Network, RelayUrl,
    Replica, Request, Response, RouteKind, Server, Uuid, device::Grant, generate_key, read_key,
};

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    key: PathBuf,
    peer: EndpointId,
    #[serde(default)]
    relays: Vec<RelayUrl>,
    seconds: u64,
    #[serde(default)]
    target: Option<EndpointAddr>,
    #[serde(default)]
    roam: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Host,
    Client,
}

impl Config {
    fn validate(&self, role: Role) -> Result<()> {
        if !(1..=300).contains(&self.seconds) || self.relays.len() > 8 {
            return Err("seconds must be 1..=300 and at most eight relays are allowed".into());
        }
        for url in &self.relays {
            // Literal addresses prevent even a configured relay name from
            // reaching an unrelated DNS service. Never bypass TLS validation.
            let host = url.host_str().ok_or("relay has no host")?;
            let ip: IpAddr = host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse()
                .map_err(|_| "relay must use a literal IP address, not DNS")?;
            if url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || !external_unicast(ip)
                || url.port_or_known_default() == Some(0)
            {
                return Err("relay must be an explicit external HTTPS unicast address without credentials, query, or fragment".into());
            }
        }
        if self.roam && (role != Role::Client || self.relays.is_empty()) {
            return Err("roam requires a client and an explicit controlled relay".into());
        }
        match (role, &self.target) {
            (Role::Host, None) => {}
            (Role::Host, Some(_)) => {
                return Err("host configuration must not contain a target".into());
            }
            (Role::Client, None) => {
                return Err("client requires the authorized host's TARGET".into());
            }
            (Role::Client, Some(target)) => {
                if target.id != self.peer || target.addrs.is_empty() || target.addrs.len() > 16 {
                    return Err("target must name the pinned peer and contain 1..=16 routes".into());
                }
                if target
                    .ip_addrs()
                    .any(|addr| addr.port() == 0 || !external_unicast(addr.ip()))
                {
                    return Err("target direct routes must be external unicast addresses with nonzero ports".into());
                }
                if target.relay_urls().any(|url| !self.relays.contains(url)) {
                    return Err("target contains an unconfigured relay".into());
                }
            }
        }
        Ok(())
    }
}

fn external_unicast(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(ip) => !ip.is_broadcast() && !ip.is_link_local(),
        IpAddr::V6(ip) => {
            !ip.is_unicast_link_local()
                && ip
                    .to_ipv4_mapped()
                    .is_none_or(|ip| external_unicast(IpAddr::V4(ip)))
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if let [command, path] = args.as_slice()
        && command == "key"
    {
        println!("PUBLIC_ID {}", generate_key(Path::new(path))?);
        return Ok(());
    }
    let [consent, role, path] = args.as_slice() else {
        return Err("usage: wan_pair key PATH | --authorized-pair host|client CONFIG.json".into());
    };
    if consent != "--authorized-pair" {
        return Err(
            "network access requires --authorized-pair and a configured peer you control".into(),
        );
    }
    let role = match role.as_str() {
        "host" => Role::Host,
        "client" => Role::Client,
        _ => return Err("role must be host or client".into()),
    };
    let config: Config = serde_json::from_slice(&std::fs::read(path)?)?;
    config.validate(role)?;
    let secret = read_key(&config.key)?;
    if secret.public() == config.peer {
        return Err("the local key and pinned peer must be different".into());
    }
    let duration = Duration::from_secs(config.seconds);
    let network = Network {
        secret,
        relays: config.relays.clone(),
    };
    match role {
        Role::Host => host(network, config.peer, duration).await,
        Role::Client => {
            let target = config.target.ok_or("missing target")?;
            let client =
                tokio::time::timeout(Duration::from_secs(15), Client::connect(network, target))
                    .await??;
            let result = tokio::time::timeout(duration, exercise(&client, config.roam)).await;
            client.close().await;
            result??;
            Ok(())
        }
    }
}

async fn host(network: Network, peer: EndpointId, duration: Duration) -> Result<()> {
    let use_relay = !network.relays.is_empty();
    let endpoint = network.bind().await?;
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "stty raw -echo || exit; count=0; printf 'WAN-READY\\r\\n'; \
         while IFS= read -r line; do \
           case \"$line\" in \
             write) count=$((count + 1)); printf 'WAN-W=%s\\r\\n' \"$count\" ;; \
             report) printf 'WAN-REPORT=%s\\r\\n' \"$count\" ;; \
             *) printf 'WAN-BAD-INPUT\\r\\n' ;; \
           esac; \
         done",
    ]);
    let host = Host::new(vec![Launch {
        command,
        options: Default::default(),
        history: None,
    }])?;
    let (pair, _incoming) = tokio::sync::mpsc::channel(1);
    let server = Server::on_endpoint(
        endpoint.clone(),
        host,
        [(
            peer,
            Grant {
                access: Access {
                    write: true,
                    history: true,
                    files: false,
                },
                session: None,
                expires: None,
            },
        )]
        .into(),
        None,
        pair,
    );
    let result = async {
        if use_relay {
            tokio::time::timeout(Duration::from_secs(10), async {
                let mut addresses = endpoint.watch_addr();
                loop {
                    if addresses.get().relay_urls().next().is_some() {
                        break;
                    }
                    addresses.updated().await?;
                }
                Ok::<_, Box<dyn std::error::Error>>(())
            })
            .await??;
        }
        let mut target = server.addr();
        target.addrs.retain(|route| match route {
            iroh::TransportAddr::Ip(addr) => external_unicast(addr.ip()),
            iroh::TransportAddr::Relay(_) => true,
            _ => false,
        });
        if target.addrs.is_empty() {
            return Err("no external target routes are available".into());
        }
        println!("TARGET {}", serde_json::to_string(&target)?);
        println!(
            "DISPOSABLE_HOST seconds={} pinned_peer={peer}",
            duration.as_secs()
        );
        tokio::select! {
            // A lifetime bound, not a polling or discovery timer.
            _ = tokio::time::sleep(duration) => {},
            result = tokio::signal::ctrl_c() => result?,
        }
        Ok(())
    }
    .await;
    server.shutdown().await;
    result
}

async fn input(client: &Client, id: Uuid, bytes: &[u8]) -> Result<()> {
    if !matches!(
        client
            .call(Request::Input {
                id,
                bytes: bytes.to_vec()
            })
            .await?,
        Response::Input(InputStatus::Accepted { .. })
    ) {
        return Err("input was not accepted".into());
    }
    Ok(())
}

async fn expect(replica: &mut Replica, client: &Client, expected: &str) -> Result<()> {
    loop {
        let screen = replica.session()?.screen_text()?;
        if screen.contains("WAN-BAD-INPUT") {
            return Err("unexpected PTY input".into());
        }
        if screen.lines().any(|line| line.trim_end() == expected) {
            return Ok(());
        }
        replica.watch(client).await?;
    }
}

async fn exercise(client: &Client, roam: bool) -> Result<()> {
    let Response::Sessions(sessions) = client.call(Request::List).await? else {
        return Err("expected session list".into());
    };
    if sessions.len() != 1 {
        return Err("target is not a dedicated single-PTY host".into());
    }
    let session = sessions[0];
    if !matches!(client.call(Request::Attach { session }).await?, Response::Attached(id) if id == session)
    {
        return Err("attachment failed".into());
    }
    if !matches!(client.call(Request::Claim).await?, Response::Ok) {
        return Err("claim failed".into());
    }
    let mut replica = Replica::new();
    replica.sync(client).await?;
    expect(&mut replica, client, "WAN-READY").await?;
    let seed = Uuid::new_v4();
    let generation = client.generation();
    let mut routes = client.subscribe_route_health().await?;
    for count in 1..=5 {
        let expected = match count {
            2 | 3 => RouteKind::Relay,
            _ => RouteKind::Direct,
        };
        if roam {
            println!("WAIT sample={count} selected={expected:?} (operator controls network)");
            routes
                .wait_for(|route| route.connected && route.selected == Some(expected))
                .await?;
        }
        let start = Instant::now();
        input(
            client,
            if count == 1 { seed } else { Uuid::new_v4() },
            b"write\n",
        )
        .await?;
        expect(&mut replica, client, &format!("WAN-W={count}")).await?;
        let elapsed = start.elapsed();
        let route = client.route_health().await?;
        if roam && route.selected != Some(expected) {
            return Err("path changed during the sample".into());
        }
        println!(
            "PTY_ROUND_TRIP sample={count} elapsed_us={} selected={:?}",
            elapsed.as_micros(),
            route.selected
        );
    }
    if client.generation() != generation {
        return Err("transport replacement during the five writes is not migration".into());
    }
    client.disconnect().await;
    client.network_change().await?;
    client.reconnect().await?;
    if client.generation() <= generation {
        return Err("reconnect did not change generation".into());
    }
    // Sync must use the saved attachment; never issue a second Attach.
    replica.sync(client).await?;
    if !matches!(
        client
            .call(Request::Input {
                id: Uuid::new_v4(),
                bytes: b"write\n".to_vec()
            })
            .await,
        Err(terminal_engine_remote::Error::Invalid(_))
    ) {
        return Err("reconnect restored writer authority".into());
    }
    if !matches!(client.call(Request::Claim).await?, Response::Ok) {
        return Err("explicit reclaim failed".into());
    }
    input(client, seed, b"write\n").await?;
    input(client, Uuid::new_v4(), b"report\n").await?;
    expect(&mut replica, client, "WAN-REPORT=5").await?;
    for path in client.paths().await?.iter().filter(|path| path.selected) {
        println!(
            "SELECTED direct={} rtt_us={}",
            path.direct,
            path.rtt.as_micros()
        );
    }
    println!(
        "PASS configured-pair: five exact PTY writes, deduplicated retry, saved attachment, explicit reclaim; WAN topology is operator-supplied"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_engine_remote::SecretKey;

    fn config() -> Config {
        Config {
            key: PathBuf::from("unused"),
            peer: SecretKey::generate().public(),
            relays: Vec::new(),
            seconds: 60,
            target: None,
            roam: false,
        }
    }

    #[test]
    fn client_rejects_wrong_peer_and_local_routes_before_dial() {
        let mut cfg = config();
        cfg.target = Some(
            EndpointAddr::new(SecretKey::generate().public())
                .with_ip_addr("192.0.2.1:4433".parse().unwrap()),
        );
        assert!(cfg.validate(Role::Client).is_err());
        for addr in [
            "127.0.0.1:4433",
            "[::ffff:127.0.0.1]:4433",
            "224.0.0.1:4433",
            "192.0.2.1:0",
        ] {
            cfg.target = Some(EndpointAddr::new(cfg.peer).with_ip_addr(addr.parse().unwrap()));
            assert!(cfg.validate(Role::Client).is_err(), "{addr}");
        }
    }

    #[test]
    fn client_rejects_unconfigured_relay_and_dns_before_dial() {
        let mut cfg = config();
        cfg.target =
            Some(EndpointAddr::new(cfg.peer).with_relay_url("https://192.0.2.1".parse().unwrap()));
        assert!(cfg.validate(Role::Client).is_err());
        for relay in [
            "https://relay.invalid",
            "http://192.0.2.1",
            "https://127.0.0.1",
            "https://user:pass@192.0.2.1",
        ] {
            cfg.relays = vec![relay.parse().unwrap()];
            assert!(cfg.validate(Role::Host).is_err(), "{relay}");
        }
        cfg.relays = vec!["https://192.0.2.1".parse().unwrap()];
        assert!(cfg.validate(Role::Client).is_ok());
        cfg.roam = true;
        assert!(cfg.validate(Role::Client).is_ok());
        cfg.target = None;
        assert!(cfg.validate(Role::Host).is_err());
        cfg.target =
            Some(EndpointAddr::new(cfg.peer).with_ip_addr("192.0.2.1:4433".parse().unwrap()));
        cfg.relays.clear();
        assert!(cfg.validate(Role::Client).is_err());
    }
}
