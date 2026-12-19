//! Controlled tc profiles with numbered input and a transfer spanning each NAT change.
use std::{
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use patchbay::{Device, LinkCondition, LinkDirection, Router};
use terminal_engine_remote::{
    Access, CHUNK, Change, Client, Cursor, Delta, Error, Files, Host, InputStatus, Launch,
    Lifecycle, Network, Replica, Request, Response, SecretKey, Server, Uuid,
};
use tokio::sync::{mpsc, watch};

use super::topology::{Topology, expect_output};

const FRAME_BYTES: usize = 32;

#[derive(Clone, Copy)]
struct Profile {
    name: &'static str,
    condition: LinkCondition,
    evidence: &'static [&'static str],
}

const PROFILES: &[Profile] = &[
    Profile {
        name: "delay-jitter",
        condition: LinkCondition::new().latency_ms(20).jitter_ms(8),
        evidence: &["netem", "delay 20ms", "8ms"],
    },
    Profile {
        name: "random-loss",
        condition: LinkCondition::new().latency_ms(10).random_loss(2.0),
        evidence: &["netem", "delay 10ms", "loss 2%"],
    },
    Profile {
        name: "burst-loss",
        condition: LinkCondition::new().latency_ms(10).bursty_loss(2.0),
        evidence: &["netem", "delay 10ms", "gemodel"],
    },
    Profile {
        name: "reorder-duplicate",
        condition: LinkCondition::new()
            .latency_ms(20)
            .reorder_pct(10.0)
            .duplicate_pct(2.0),
        evidence: &["netem", "delay 20ms", "reorder 10%", "duplicate 2%"],
    },
    Profile {
        name: "bottleneck",
        condition: LinkCondition::new()
            .latency_ms(15)
            .rate_mbit(1)
            .buffer_ms(50),
        evidence: &["netem", "delay 15ms", "tbf", "rate 1Mbit"],
    },
];

pub(super) async fn run(
    topology: &Topology,
    quick: bool,
    rounds: usize,
    selected: &str,
    direction: &str,
) -> Result<()> {
    for profile in PROFILES
        .iter()
        .copied()
        .filter(|profile| selected == "all" || selected == profile.name)
    {
        let result = case(topology, profile, direction, rounds, quick).await;
        // The topology is reused by later cases, including the existing 1.2 cases.
        let client_reset = topology
            .client
            .iface("eth0")
            .context("client interface")?
            .clear_condition(LinkDirection::Both)
            .await;
        let host_reset = topology
            .host
            .iface("eth0")
            .context("host interface")?
            .clear_condition(LinkDirection::Both)
            .await;
        result?;
        client_reset?;
        host_reset?;
        println!(
            "PASS controlled profile={} direction={direction} transitions={rounds}: numbered writer and observer, byte-exact staged transfers, same connection/generation, no replay",
            profile.name
        );
    }
    Ok(())
}

async fn apply(device: &Device, profile: Profile, enabled: bool) -> Result<()> {
    let iface = device.iface("eth0").context("controlled interface")?;
    iface.clear_condition(LinkDirection::Both).await?;
    if !enabled {
        return Ok(());
    }
    // Configure each sender's egress independently. This also makes one-way faults explicit.
    iface
        .set_condition(profile.condition, LinkDirection::Egress)
        .await?;
    device.run_sync(move || {
        let output = Command::new("tc")
            .args(["qdisc", "show", "dev", "eth0"])
            .output()?;
        let state = String::from_utf8_lossy(&output.stdout);
        ensure!(
            output.status.success() && profile.evidence.iter().all(|part| state.contains(part)),
            "profile {} is not active in the kernel: {state}",
            profile.name
        );
        println!(
            "CONTROLLED_QDISC profile={} verified_sender_egress={state}",
            profile.name
        );
        Ok(())
    })?;
    Ok(())
}

async fn case(
    topology: &Topology,
    profile: Profile,
    direction: &str,
    rounds: usize,
    quick: bool,
) -> Result<()> {
    topology
        .client
        .iface("eth0")
        .context("client interface")?
        .replug(topology.first.id())
        .await?;
    apply(&topology.client, profile, direction != "host-send").await?;
    apply(&topology.host, profile, direction != "client-send").await?;
    let key = SecretKey::generate();
    let observer_key = SecretKey::generate();
    let peer = key.public();
    let observer_peer = observer_key.public();
    let shared = tempfile::tempdir()?;
    let root = shared.path().to_owned();
    let server = Arc::new(
        topology
            .host
            .spawn(async move |_| {
                Server::bind(
                    Network::direct(SecretKey::generate()),
                    Host::new(vec![launch()])?,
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
            .context("controlled host worker")??,
    );
    let addr = server.addr();
    let exercise = Exercise {
        server: server.clone(),
        device: topology.client.clone(),
        first: topology.first.clone(),
        alternate: topology.alternate.clone(),
        profile,
        client_shaped: direction != "host-send",
        rounds,
        frames_between_changes: if quick { 2 } else { 8 },
    };
    let worker = topology.client.spawn_thread(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(exercise.run(key, observer_key, addr))
    })?;
    let result = tokio::task::spawn_blocking(move || worker.join())
        .await
        .context("joining controlled worker")
        .and_then(|result| result.map_err(|_| anyhow::anyhow!("controlled worker panicked")))
        .and_then(|result| result);
    let server = Arc::try_unwrap(server)
        .map_err(|_| anyhow::anyhow!("controlled server is still borrowed after worker exit"))?;
    server.shutdown().await;
    result
}
struct Exercise {
    server: Arc<Server>,
    device: Device,
    first: Router,
    alternate: Router,
    profile: Profile,
    client_shaped: bool,
    rounds: usize,
    frames_between_changes: usize,
}

struct TransitionProgress {
    writer: watch::Receiver<usize>,
    observer: watch::Receiver<usize>,
    phase: watch::Sender<usize>,
    stop: watch::Sender<bool>,
}

impl TransitionProgress {
    async fn wait_for_both(&mut self, target: usize) -> Result<()> {
        self.writer.wait_for(|frames| *frames >= target).await?;
        self.observer.wait_for(|frames| *frames >= target).await?;
        Ok(())
    }
}

impl Exercise {
    async fn run(
        self,
        key: SecretKey,
        observer_key: SecretKey,
        addr: iroh::EndpointAddr,
    ) -> Result<()> {
        let client = Client::connect(Network::direct(key), addr.clone()).await?;
        let observer = match Client::connect(Network::direct(observer_key), addr).await {
            Ok(observer) => observer,
            Err(error) => {
                client.close().await;
                return Err(error.into());
            }
        };
        let result = tokio::time::timeout(
            Duration::from_secs(15 + self.rounds as u64 * 10),
            self.exercise(&client, &observer),
        )
        .await
        .context("controlled transition deadline")
        .and_then(|result| result);
        observer.close().await;
        client.close().await;
        result
    }

    async fn exercise(&self, client: &Client, observer: &Client) -> Result<()> {
        let Response::Sessions(sessions) = client.call(Request::List).await? else {
            bail!("missing controlled sessions");
        };
        ensure!(sessions.len() == 1, "expected one controlled PTY");
        let session = sessions[0];
        client.call(Request::Attach { session }).await?;
        client.call(Request::Claim).await?;
        observer.call(Request::Attach { session }).await?;
        observer_permissions(observer).await?;
        let mut writer = ready(client).await?;
        let mut reader = ready(observer).await?;
        let active = self.server.active();
        ensure!(
            active.len() == 2,
            "expected writer and observer connections"
        );
        let (stop, stopped) = watch::channel(false);
        let (phase, _) = watch::channel(0usize);
        let (written, writer_progress) = watch::channel(0usize);
        let (observed, observer_progress) = watch::channel(0usize);
        let progress = TransitionProgress {
            writer: writer_progress,
            observer: observer_progress,
            phase,
            stop,
        };
        tokio::try_join!(
            numbered(
                client,
                observer,
                &mut writer,
                &mut reader,
                stopped,
                written,
                observed
            ),
            self.transitions(client, observer, progress),
        )?;
        ensure!(
            client.lifecycle() == Lifecycle::Connected
                && observer.lifecycle() == Lifecycle::Connected,
            "controlled connection disconnected"
        );
        let after = self.server.active();
        ensure!(
            after.len() == active.len()
                && active
                    .iter()
                    .all(|before| after.iter().any(|next| next.id == before.id
                        && next.peer == before.peer
                        && next.session == before.session)),
            "controlled connection or attachment changed"
        );
        ensure!(
            client
                .paths()
                .await?
                .iter()
                .any(|path| path.direct && path.selected),
            "controlled direct path not selected"
        );
        Ok(())
    }

    async fn transitions(
        &self,
        client: &Client,
        observer: &Client,
        mut progress: TransitionProgress,
    ) -> Result<()> {
        let generation = client.generation();
        let observer_generation = observer.generation();
        for round in 1..=self.rounds {
            let baseline = *progress.writer.borrow();
            progress
                .wait_for_both(baseline + self.frames_between_changes)
                .await?;
            let (staged, staging) = watch::channel(false);
            tokio::try_join!(biased;
                transfer(client, round, progress.phase.subscribe(), staged),
                self.migrate(client, observer, round, staging, &progress.phase),
            )?;
            let target = *progress.writer.borrow() + 2;
            progress.wait_for_both(target).await?;
            ensure!(
                client.generation() == generation,
                "writer reconnected during NAT transition"
            );
            ensure!(
                observer.generation() == observer_generation,
                "observer reconnected during NAT transition"
            );
        }
        progress.stop.send_replace(true);
        Ok(())
    }

    async fn migrate(
        &self,
        client: &Client,
        observer: &Client,
        round: usize,
        mut staging: watch::Receiver<bool>,
        phase: &watch::Sender<usize>,
    ) -> Result<()> {
        staging.wait_for(|staged| *staged).await?;
        let before = self.device.ip().context("source address")?;
        let target = if round % 2 == 1 {
            &self.alternate
        } else {
            &self.first
        };
        let start = Instant::now();
        phase.send_replace(round * 2 - 1);
        self.device
            .iface("eth0")
            .context("client interface")?
            .replug(target.id())
            .await?;
        let after = self.device.ip().context("migrated address")?;
        ensure!(
            after != before,
            "NAT transition did not change the source address"
        );
        // Replug replaces the qdisc. Restore and verify the selected profile.
        apply(&self.device, self.profile, self.client_shaped).await?;
        client.network_change().await?;
        observer.network_change().await?;
        phase.send_replace(round * 2);
        println!(
            "CONTROLLED_TRANSITION round={round} from={before} to={after} elapsed_us={}",
            start.elapsed().as_micros()
        );
        Ok(())
    }
}

async fn observer_permissions(observer: &Client) -> Result<()> {
    for (operation, request) in [
        ("claim", Request::Claim),
        (
            "input",
            Request::Input {
                id: Uuid::new_v4(),
                bytes: b"denied".to_vec(),
            },
        ),
        (
            "upload",
            Request::Upload {
                name: "denied".into(),
                offset: 0,
                bytes: Vec::new(),
                finish: true,
            },
        ),
    ] {
        let result = observer.call(request).await;
        ensure!(
            matches!(&result, Err(Error::Denied)),
            "read-only observer {operation}: expected Denied, got {result:?}"
        );
    }
    Ok(())
}

fn launch() -> Launch {
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "stty raw -echo || exit; printf 'READY\\r\\n'; exec cat",
    ]);
    Launch {
        command,
        options: Default::default(),
        history: None,
    }
}

async fn ready(client: &Client) -> Result<Cursor> {
    let mut replica = Replica::new();
    replica.sync(client).await?;
    expect_output(&mut replica, client, "READY").await?;
    replica.cursor().context("controlled cursor")
}

#[derive(Clone, Copy)]
struct Frame {
    sequence: usize,
    id: Uuid,
    start: u64,
    end: u64,
}

fn byte(sequence: usize, offset: usize) -> u8 {
    match offset {
        0..16 => b"0123456789abcdef"[((sequence as u64) >> ((15 - offset) * 4)) as usize & 15],
        16 => b':',
        31 => b'\n',
        _ => b'a' + (offset - 17) as u8,
    }
}

fn check(data: &[u8], offset: &mut usize) -> Result<()> {
    for &value in data {
        ensure!(
            value == byte(*offset / FRAME_BYTES, *offset % FRAME_BYTES),
            "numbered output gap, disorder, or replay at byte {}",
            *offset
        );
        *offset += 1;
    }
    Ok(())
}

async fn numbered(
    client: &Client,
    observer: &Client,
    writer: &mut Cursor,
    reader: &mut Cursor,
    stopped: watch::Receiver<bool>,
    written: watch::Sender<usize>,
    observed: watch::Sender<usize>,
) -> Result<()> {
    let (send, receive) = mpsc::channel::<Frame>(4);
    let (observe, observations) = mpsc::channel::<Frame>(4);
    let producer = async {
        let mut sequence = 0;
        let mut end = None;
        let mut pace = tokio::time::interval(Duration::from_millis(5));
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            pace.tick().await; // Offered load, not transport-state discovery.
            let permit = send.reserve().await?;
            let observing = observe.reserve().await?;
            if *stopped.borrow() {
                break;
            }
            let id = Uuid::new_v4();
            let bytes = (0..FRAME_BYTES)
                .map(|offset| byte(sequence, offset))
                .collect();
            let Response::Input(InputStatus::Accepted { receipt, delivery }) =
                client.call(Request::Input { id, bytes }).await?
            else {
                bail!("numbered input rejected");
            };
            ensure!(
                receipt.end - receipt.start == FRAME_BYTES as u64
                    && delivery.accepted_bytes == FRAME_BYTES as u64,
                "numbered input receipt has wrong size"
            );
            if let Some(end) = end {
                ensure!(receipt.start == end, "numbered input receipt gap or replay");
            }
            end = Some(receipt.end);
            let frame = Frame {
                sequence,
                id,
                start: receipt.start,
                end: receipt.end,
            };
            permit.send(frame);
            observing.send(frame);
            sequence += 1;
        }
        drop(send);
        drop(observe);
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(
        producer,
        verify(client, writer, receive, written, true),
        verify(observer, reader, observations, observed, false)
    )?;
    Ok(())
}

async fn verify(
    client: &Client,
    cursor: &mut Cursor,
    mut frames: mpsc::Receiver<Frame>,
    progress: watch::Sender<usize>,
    writer: bool,
) -> Result<()> {
    let mut bytes = 0;
    let mut count = 0;
    while let Some(frame) = frames.recv().await {
        ensure!(frame.sequence == count, "numbered frame order changed");
        while bytes < (count + 1) * FRAME_BYTES {
            let Response::Update(update) = client.call(Request::Watch { since: *cursor }).await?
            else {
                bail!("numbered watch failed");
            };
            let Change::Delta(events) = update.change else {
                bail!("numbered journal gap");
            };
            *cursor = update.cursor;
            for event in events {
                if let Delta::Output(data) = event {
                    check(&data, &mut bytes)?;
                }
            }
        }
        if writer {
            let Response::Input(InputStatus::Accepted { receipt, delivery }) =
                client.call(Request::Receipt { id: frame.id }).await?
            else {
                bail!("numbered receipt missing");
            };
            ensure!(
                receipt.start == frame.start
                    && receipt.end == frame.end
                    && delivery.delivered_bytes == FRAME_BYTES as u64,
                "numbered receipt changed or input not delivered"
            );
        }
        count += 1;
        progress.send_replace(count);
    }
    ensure!(bytes == count * FRAME_BYTES, "extra numbered output");
    let Response::Update(update) = client
        .call(Request::Sync {
            since: Some(*cursor),
        })
        .await?
    else {
        bail!("numbered final sync failed");
    };
    let Change::Delta(events) = update.change else {
        bail!("numbered final journal gap");
    };
    ensure!(
        !events
            .iter()
            .any(|event| matches!(event, Delta::Output(data) if !data.is_empty())),
        "numbered output replay after final frame"
    );
    *cursor = update.cursor;
    println!(
        "NUMBERED consumer={} frames={count} bytes={bytes} ordered=true exact=true",
        if writer {
            "writer"
        } else {
            "read_only_observer"
        }
    );
    Ok(())
}

async fn transfer(
    client: &Client,
    round: usize,
    mut phases: watch::Receiver<usize>,
    staged: watch::Sender<bool>,
) -> Result<()> {
    let payload = (0..CHUNK * 2 + 31)
        .map(|offset| (offset % 251) as u8)
        .collect::<Vec<_>>();
    let name = format!("controlled-{round}");
    let started = Instant::now();
    for (index, bytes) in payload.chunks(CHUNK).enumerate() {
        if index > 0 {
            phases
                .wait_for(|phase| *phase >= round * 2 - usize::from(index == 1))
                .await?;
        }
        let next = index * CHUNK + bytes.len();
        let response = client
            .call(Request::Upload {
                name: name.clone(),
                offset: (index * CHUNK) as u64,
                bytes: bytes.to_vec(),
                finish: next == payload.len(),
            })
            .await?;
        ensure!(
            matches!(response, Response::Uploaded { offset } if offset == next as u64),
            "controlled upload acknowledgement changed"
        );
        if index == 0 {
            staged.send_replace(true);
        }
    }
    let local = tempfile::tempdir()?;
    let destination = local.path().join("download");
    client.download(&name, &destination).await?;
    ensure!(
        std::fs::read(destination)? == payload,
        "controlled transfer changed bytes"
    );
    println!(
        "CONTROLLED_TRANSFER round={round} bytes={} elapsed_us={} spans_nat_transition=true byte_exact=true",
        payload.len(),
        started.elapsed().as_micros()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(sequence: usize) -> Vec<u8> {
        (0..FRAME_BYTES)
            .map(|offset| byte(sequence, offset))
            .collect()
    }

    #[test]
    fn observer_detects_split_numbered_output_replay_and_missing_frames() {
        let mut bytes = frame(0);
        bytes.extend(frame(1));
        let mut offset = 0;
        for part in bytes.chunks(7) {
            check(part, &mut offset).unwrap();
        }
        assert_eq!(offset, FRAME_BYTES * 2);
        assert!(check(&frame(1), &mut offset).is_err());
        let mut offset = FRAME_BYTES * 2;
        assert!(check(&frame(3), &mut offset).is_err());
    }
}
