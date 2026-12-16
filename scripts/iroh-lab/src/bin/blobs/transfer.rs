//! The launcher owns the disposable namespace; this module verifies its live qdisc.
use std::process::Command;

use anyhow::{Context, Result, ensure};
use iroh::{SecretKey, protocol::Router};
use iroh_blobs::{BlobsProtocol, store::fs::FsStore};
use serde::Deserialize;
use terminal_engine_iroh_lab::{address, endpoint};

use super::{bench, fixture::Fixture, gate::Gate};

pub struct Netem;

#[derive(Clone, Copy, Default, Deserialize)]
pub struct Counters {
    pub bytes: u64,
    pub packets: u64,
    pub drops: u64,
}

impl Counters {
    pub fn since(self, before: Self) -> Result<Self> {
        ensure!(
            self.bytes >= before.bytes
                && self.packets >= before.packets
                && self.drops >= before.drops,
            "netem counters reset during transfer"
        );
        Ok(Self {
            bytes: self.bytes - before.bytes,
            packets: self.packets - before.packets,
            drops: self.drops - before.drops,
        })
    }
}

impl Netem {
    fn require() -> Result<Self> {
        let current = std::fs::read_link("/proc/self/ns/net")?;
        let expected = std::env::var("IROH_LAB_NETNS")
            .context("use scripts/iroh-lab/transfer-bench.sh, not blobs --benchmark directly")?;
        let parent = std::env::var("IROH_LAB_PARENT_NETNS")?;
        ensure!(
            current.to_string_lossy() == expected && expected != parent,
            "benchmark requires its own network namespace"
        );
        let profile = Self;
        profile.snapshot()?;
        Ok(profile)
    }

    pub fn snapshot(&self) -> Result<Counters> {
        let output = Command::new("tc")
            .args(["-j", "-s", "qdisc", "show", "dev", "lo"])
            .output()?;
        ensure!(output.status.success(), "cannot read live netem counters");
        let qdiscs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout)?;
        let qdisc = qdiscs
            .iter()
            .find(|q| q["kind"] == "netem" && q["root"] == true)
            .context("loopback root netem qdisc is absent")?;
        ensure!(
            qdisc["options"]["delay"]["delay"].as_f64() == Some(0.008)
                && qdisc["options"]["loss-random"]["loss"].as_f64() == Some(0.005)
                && qdisc["options"]["seed"].as_u64() == Some(42),
            "netem profile changed: expected 8ms one-way delay, 0.5% loss, seed 42"
        );
        Ok(Counters::deserialize(qdisc)?)
    }
}

pub async fn run() -> Result<()> {
    let netem = Netem::require()?;
    let fixture = Fixture::with_output_bytes(2 * 1024 * 1024).await?;
    let root = tempfile::tempdir()?;
    let provider = FsStore::load(root.path().join("provider")).await?;
    let material = provider.add_path(fixture.material.path()).await?;
    let hash = material.hash;
    ensure!(
        hash.as_bytes() == &fixture.manifest.id.0,
        "export identity changed"
    );
    let provider_key = SecretKey::generate();
    let receiver_key = SecretKey::generate();
    let provider_endpoint = endpoint(provider_key.clone(), [receiver_key.public()]).await?;
    let receiver = endpoint(receiver_key.clone(), [provider_key.public()]).await?;
    let provider_addr = address(&provider_endpoint);
    let gate = Gate::new(
        receiver_key.public(),
        fixture.grant.clone(),
        hash,
        fixture.manifest.session,
    );
    let (events, event_task) = gate.events();
    let router = Router::builder(provider_endpoint)
        .accept(
            iroh_blobs::ALPN,
            BlobsProtocol::new(&provider, Some(events)),
        )
        .spawn();
    let connection = receiver.connect(provider_addr, iroh_blobs::ALPN).await?;
    println!(
        "profile=netem rtt_ms=16 loss_percent=0.5 seed=42 recording_bytes={} digest={} samples=3 warmup_rounds=1",
        fixture.manifest.size, hash
    );
    println!(
        "path=private-ipv4-loopback root_qdisc=netem relays=disabled discovery=disabled external_interfaces=absent"
    );
    bench::compare_samples(&fixture, &connection, hash, 3, Some(&netem)).await?;
    connection.close(0u32.into(), b"benchmark finished");
    router.shutdown().await?;
    event_task.abort();
    let _ = event_task.await;
    receiver.close().await;
    fixture.close().await;
    Ok(())
}
