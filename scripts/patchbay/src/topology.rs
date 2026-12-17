use std::{
    fs::{self, OpenOptions},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use nix::{
    mount::{MsFlags, mount},
    sched::{CloneFlags, unshare},
};
use patchbay::{Device, Lab, LinkCondition, LinkDirection, Nat, Router, RouterPreset};
use terminal_engine_remote::{
    Access, CHUNK, Client, Error, Files, Host, InputStatus, Launch, Lifecycle, Network, Replica,
    Request, Response, SecretKey, Server, Uuid,
};
use tokio::time::timeout;

// A timeout cancels an in-flight mutation while the link is down. It is not a
// discovery delay: completion is forbidden until the network recovers.
const OUTAGE_DEADLINE: Duration = Duration::from_millis(250);
const CASE_DEADLINE: Duration = Duration::from_secs(15);

pub fn bootstrap() -> Result<()> {
    for (program, argument) in [("nft", "--version"), ("tc", "-V")] {
        let output = Command::new(program)
            .arg(argument)
            .output()
            .with_context(|| format!("{program} must be executable in PATH"))?;
        ensure!(output.status.success(), "{program} version check failed");
    }
    ensure!(
        Command::new("/bin/sh")
            .args(["-c", "command -v stty >/dev/null"])
            .status()?
            .success(),
        "/bin/sh and stty are required"
    );
    OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .context("a usable PTY multiplexer and devpts mount are required")?;

    let host_user = fs::read_link("/proc/self/ns/user")?;
    let host_net = fs::read_link("/proc/self/ns/net")?;
    let host_mount = fs::read_link("/proc/self/ns/mnt")?;
    patchbay::init_userns().context("unprivileged user namespaces are unavailable")?;
    ensure!(
        fs::read_link("/proc/self/ns/user")? != host_user,
        "user namespace did not change; refusing to continue"
    );
    // The outer sandbox is an additional barrier. Even the lab coordinator has
    // no host interfaces, routes, or nftables namespace. Never bypass this.
    unshare(CloneFlags::CLONE_NEWNET | CloneFlags::CLONE_NEWNS)
        .context("private network and mount namespaces are unavailable")?;
    ensure!(
        fs::read_link("/proc/self/ns/net")? != host_net
            && fs::read_link("/proc/self/ns/mnt")? != host_mount,
        "network or mount namespace did not change; refusing to continue"
    );
    mount(
        None::<&str>,
        "/",
        None::<&str>,
        MsFlags::MS_REC | MsFlags::MS_PRIVATE,
        None::<&str>,
    )
    .context("cannot make sandbox mounts private")?;
    patchbay::check_caps().context("namespace networking capabilities are unavailable")?;
    Ok(())
}

pub struct Topology {
    // Retain the lab until every endpoint, PTY, and device task has stopped.
    _lab: Lab,
    host: Device,
    client: Device,
    first: Router,
    alternate: Router,
}

pub async fn prepare() -> Result<Topology> {
    timeout(Duration::from_secs(10), async {
        let lab = Lab::new().await?;
        let public = lab
            .add_router("host-router")
            .preset(RouterPreset::PublicV4)
            .build()
            .await?;
        let first = lab
            .add_router("nat-a")
            .preset(RouterPreset::PublicV4)
            .nat(Nat::Moderate)
            .downstream_cidr("10.71.0.0/24".parse()?)
            .build()
            .await?;
        let alternate = lab
            .add_router("nat-b")
            .preset(RouterPreset::PublicV4)
            .nat(Nat::Moderate)
            .downstream_cidr("10.72.0.0/24".parse()?)
            .build()
            .await?;
        let host = lab
            .add_device("pty-host")
            .iface("eth0", public.id())
            .build()
            .await?;
        let client = lab
            .add_device("terminal-client")
            .iface("eth0", first.id())
            .build()
            .await?;
        // Exercise tc/netem during preflight, not midway through assertions.
        client
            .iface("eth0")
            .context("client interface")?
            .set_condition(LinkCondition::new().latency_ms(1), LinkDirection::Both)
            .await?;
        // Patchbay 0.7 logs some tc failures without returning an error.
        // Read kernel state so missing sch_netem produces an explicit skip.
        client.run_sync(|| {
            let output = Command::new("tc")
                .args(["qdisc", "show", "dev", "eth0"])
                .output()
                .context("reading the namespace qdisc")?;
            ensure!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("netem"),
                "tc netem is unavailable in the private namespace (kernel sch_netem required)"
            );
            Ok(())
        })?;
        Ok(Topology {
            _lab: lab,
            host,
            client,
            first,
            alternate,
        })
    })
    .await
    .context("namespace topology setup deadline")?
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Outage,
    Migration,
    Shaped,
}

pub async fn run(topology: &Topology, selection: &str) -> Result<()> {
    if selection == "all" || selection == "outage" {
        case(topology, Scenario::Outage)
            .await
            .context("outage and recovery")?;
        println!(
            "PASS outage: attachment recovered, sibling lease isolated, no input replay, active transfer, read-only observer"
        );
    }
    if selection == "all" || selection == "migration" {
        case(topology, Scenario::Migration)
            .await
            .context("NAT path migration")?;
        println!(
            "PASS migration: new NAT path, isolated sibling lease, exact PTY input count, active transfer, read-only observer"
        );
    }
    if selection == "all" || selection == "shaped" {
        case(topology, Scenario::Shaped)
            .await
            .context("shaped direct address migration")?;
        println!(
            "PASS shaped: simulated delay/loss/rate cap, changed source address, same connection/generation, exact PTY count, byte-exact transfer, read-only observer"
        );
    }
    Ok(())
}

async fn case(topology: &Topology, scenario: Scenario) -> Result<()> {
    // Each scenario starts on the first subnet, even when "all" runs them
    // sequentially.
    topology
        .client
        .iface("eth0")
        .context("client interface")?
        .replug(topology.first.id())
        .await?;
    topology
        .client
        .iface("eth0")
        .context("client interface")?
        .clear_condition(LinkDirection::Both)
        .await?;
    let key = SecretKey::generate();
    let peer = key.public();
    let observer_key = SecretKey::generate();
    let observer_peer = observer_key.public();
    let shared = tempfile::tempdir()?;
    let root = shared.path().to_owned();
    let server = topology
        .host
        .spawn(async move |_| {
            let host = Host::new(vec![launch(), launch()])?;
            Server::bind(
                Network::direct(SecretKey::generate()),
                host,
                [
                    (peer, Access::ALL),
                    (
                        observer_peer,
                        Access {
                            write: false,
                            history: true,
                            files: false,
                        },
                    ),
                ]
                .into(),
                Some(Files::new(root, (CHUNK * 3) as u64)?),
            )
            .await
        })?
        .await
        .context("host namespace worker")??;
    let addr = server.addr();
    let alternate = topology.alternate.clone();
    // Replica owns thread-affine native state. Keep its reactor and sockets
    // on one dedicated thread inside the client's network namespace.
    let device = topology.client.clone();
    let task = topology.client.spawn_thread(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async move {
                let client = Client::connect(Network::direct(key.clone()), addr.clone()).await?;
                let sibling = Client::connect(Network::direct(key), addr.clone()).await?;
                let observer = Client::connect(Network::direct(observer_key), addr).await?;
                let active = server_identity(&client).await?;
                if scenario == Scenario::Shaped {
                    shape(&device).await?;
                }
                let result = timeout(CASE_DEADLINE, async {
                    let Response::Sessions(sessions) = client.call(Request::List).await? else {
                        bail!("expected session list")
                    };
                    ensure!(sessions.len() == 2, "expected two genuine PTYs");
                    let session = sessions[0];
                    client.call(Request::Attach { session }).await?;
                    client.call(Request::Claim).await?;
                    observer.call(Request::Attach { session }).await?;
                    ensure!(
                        matches!(observer.call(Request::Claim).await, Err(Error::Remote(_))),
                        "read-only observer acquired writer authority"
                    );
                    let mut observed = Replica::new();
                    observed.sync(&observer).await?;
                    expect_output(&mut observed, &observer, "READY").await?;
                    // A second tab uses the same device key but a separate lease.
                    sibling
                        .call(Request::Attach {
                            session: sessions[1],
                        })
                        .await?;
                    sibling.call(Request::Claim).await?;
                    let mut replica = Replica::new();
                    replica.sync(&client).await?;
                    expect_output(&mut replica, &client, "READY").await?;
                    let seed = Uuid::new_v4();
                    input(&client, seed, b"write\n").await?;
                    expect_output(&mut replica, &client, "W=1").await?;
                    if scenario == Scenario::Outage {
                        outage(&client, &device, &mut replica, seed).await?;
                    } else {
                        migration(&client, &device, &alternate, &mut replica).await?;
                        if scenario == Scenario::Shaped {
                            // Replug creates a new link. Apply and verify the impairment
                            // again so the transfer also runs through the shaped link.
                            shape(&device).await?;
                        }
                        ensure!(
                            server_identity(&client).await? == active,
                            "address migration reconnected the client"
                        );
                    }
                    sibling.network_change().await?;
                    input(&sibling, Uuid::new_v4(), b"write\n").await?;
                    let mut sibling_replica = Replica::new();
                    sibling_replica.sync(&sibling).await?;
                    expect_output(&mut sibling_replica, &sibling, "W=1").await?;
                    observer.network_change().await?;
                    // The read-only connection retains its attachment across the
                    // same fault while a writer, file streams, and sibling run.
                    tokio::try_join!(
                        transfer(&client, &mut replica),
                        expect_output(&mut observed, &observer, "W=3"),
                    )?;
                    expect_output(&mut observed, &observer, "REPORT=3").await?;
                    ensure!(
                        !replica
                            .session()?
                            .read("screen", "plain")?
                            .contains("BAD-INPUT"),
                        "PTY received unexpected input"
                    );
                    ensure!(
                        client
                            .paths()
                            .await?
                            .iter()
                            .any(|path| path.direct && path.selected),
                        "expected an isolated direct QUIC path, not a relay"
                    );
                    Ok(())
                })
                .await
                .context("PTY network scenario deadline")
                .and_then(|result| result);
                client.close().await;
                sibling.close().await;
                observer.close().await;
                result
            })
    })?;
    let result = tokio::task::spawn_blocking(move || task.join())
        .await
        .context("joining client worker")?
        .map_err(|_| anyhow::anyhow!("client namespace worker panicked"))?;
    server.shutdown().await;
    result
}

async fn outage(client: &Client, device: &Device, replica: &mut Replica, seed: Uuid) -> Result<()> {
    let iface = device.iface("eth0").context("client interface")?;
    iface.link_down().await?;
    let lost = Uuid::new_v4();
    match timeout(
        OUTAGE_DEADLINE,
        client.call(Request::Input {
            id: lost,
            bytes: b"write\n".to_vec(),
        }),
    )
    .await
    {
        Err(_) => {} // Cancellation closes the uncertain command stream.
        Ok(Err(Error::Uncertain(_) | Error::Disconnected(_) | Error::Io(_))) => {}
        other => bail!("mutation unexpectedly completed during total outage: {other:?}"),
    }
    iface.link_up().await?;
    client.network_change().await?;
    client.reconnect().await?;
    ensure!(
        client.lifecycle() == Lifecycle::Connected,
        "recovery did not connect"
    );
    // Sync uses the saved attachment; this never issues another Attach.
    replica.sync(client).await?;
    ensure!(
        matches!(
            client.call(Request::Receipt { id: lost }).await?,
            Response::Input(InputStatus::Unknown)
        ),
        "input sent during a complete outage reached the host"
    );
    ensure!(
        matches!(
            client
                .call(Request::Input {
                    id: Uuid::new_v4(),
                    bytes: b"write\n".to_vec(),
                })
                .await,
            Err(Error::Remote(_))
        ),
        "reconnect restored writer authority"
    );
    client.call(Request::Claim).await?;
    // An explicit retry of accepted input must also retain its original effect.
    input(client, seed, b"write\n").await?;
    input(client, Uuid::new_v4(), b"report\n").await?;
    expect_output(replica, client, "REPORT=1").await?;
    input(client, Uuid::new_v4(), b"write\n").await?;
    expect_output(replica, client, "W=2").await?;
    Ok(())
}

async fn migration(
    client: &Client,
    device: &Device,
    alternate: &Router,
    replica: &mut Replica,
) -> Result<()> {
    let before = device.ip().context("initial client address")?;
    device
        .iface("eth0")
        .context("client interface")?
        .replug(alternate.id())
        .await?;
    let after = device.ip().context("migrated client address")?;
    ensure!(
        before != after,
        "migration did not change the source subnet"
    );
    ensure!(
        after.octets()[..3] == [10, 72, 0],
        "wrong destination subnet"
    );
    client.network_change().await?;
    // Do not reconnect or reclaim. A successful write proves that the existing
    // authenticated QUIC connection, attachment, and writer survived NAT rebinding.
    input(client, Uuid::new_v4(), b"write\n").await?;
    expect_output(replica, client, "W=2").await?;
    input(client, Uuid::new_v4(), b"report\n").await?;
    expect_output(replica, client, "REPORT=2").await?;
    ensure!(
        client.lifecycle() == Lifecycle::Connected,
        "migration disconnected"
    );
    Ok(())
}

async fn server_identity(client: &Client) -> Result<u64> {
    client.diagnostics().await["generation"]
        .as_u64()
        .context("client connection generation")
}

async fn shape(device: &Device) -> Result<()> {
    device
        .iface("eth0")
        .context("client interface")?
        .set_condition(
            LinkCondition::new()
                .latency_ms(20)
                .loss_pct(1.0)
                .rate_mbit(4),
            LinkDirection::Both,
        )
        .await?;
    // Patchbay can log a failed tc mutation without returning it. Check the
    // kernel configuration, not merely the builder's requested condition.
    device.run_sync(|| {
        let output = Command::new("tc")
            .args(["qdisc", "show", "dev", "eth0"])
            .output()?;
        let state = String::from_utf8_lossy(&output.stdout);
        ensure!(
            output.status.success()
                && state.contains("netem")
                && state.contains("delay 20ms")
                && state.contains("loss 1%")
                && state.contains("tbf")
                && state.contains("rate 4Mbit"),
            "requested delay/loss/rate cap is not active: {state}"
        );
        println!("SIMULATED_LINK {state}");
        Ok(())
    })?;
    Ok(())
}

pub(super) async fn input(client: &Client, id: Uuid, bytes: &[u8]) -> Result<()> {
    ensure!(
        matches!(
            client
                .call(Request::Input {
                    id,
                    bytes: bytes.to_vec()
                })
                .await?,
            Response::Input(InputStatus::Accepted { .. })
        ),
        "expected an input receipt"
    );
    Ok(())
}

pub(super) async fn expect_output(
    replica: &mut Replica,
    client: &Client,
    expected: &str,
) -> Result<()> {
    loop {
        let screen = replica.session()?.read("screen", "plain")?;
        if screen.lines().any(|line| line.trim_end() == expected) {
            return Ok(());
        }
        ensure!(
            !screen.contains("BAD-INPUT"),
            "PTY received unexpected input"
        );
        replica.watch(client).await?;
    }
}

pub(super) fn launch() -> Launch {
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "stty raw -echo || exit; count=0; printf 'READY\\r\\n'; \
         while IFS= read -r line; do \
           case \"$line\" in \
             write) count=$((count + 1)); printf 'W=%s\\r\\n' \"$count\" ;; \
             report) printf 'REPORT=%s\\r\\n' \"$count\" ;; \
             *) printf 'BAD-INPUT\\r\\n' ;; \
           esac; \
         done",
    ]);
    Launch {
        command,
        options: Default::default(),
        history: None,
    }
}

async fn transfer(client: &Client, replica: &mut Replica) -> Result<()> {
    let local = tempfile::tempdir()?;
    let source = local.path().join("source");
    let destination = local.path().join("download");
    let payload = (0..CHUNK * 2 + 31)
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    fs::write(&source, &payload)?;
    // These futures share one authenticated QUIC connection. A blocked watch
    // must not serialize input or either direction of the file transfer.
    tokio::try_join!(
        async {
            client
                .upload(&source, "payload")
                .await
                .map_err(anyhow::Error::from)
        },
        input(client, Uuid::new_v4(), b"write\n"),
        expect_output(replica, client, "W=3"),
    )?;
    tokio::try_join!(
        async {
            client
                .download("payload", &destination)
                .await
                .map_err(anyhow::Error::from)
        },
        input(client, Uuid::new_v4(), b"report\n"),
        expect_output(replica, client, "REPORT=3"),
    )?;
    ensure!(
        fs::read(destination)? == payload,
        "network transfer changed bytes"
    );
    Ok(())
}
