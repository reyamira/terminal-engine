use std::{
    io::{Read, Seek},
    time::Instant,
};

use anyhow::{Result, ensure};
use iroh::endpoint::Connection;
use iroh_blobs::{Hash, api::Store, store::fs::FsStore};
use terminal_engine_remote::{
    CHUNK,
    artifact::{Id, Manifest},
};

use super::fixture::Fixture;

pub fn verify_file(file: &mut std::fs::File, manifest: &Manifest) -> Result<()> {
    ensure!(
        file.metadata()?.len() == manifest.size,
        "destination size mismatch"
    );
    file.rewind()?;
    let mut buffer = vec![0; CHUNK];
    let mut content = blake3::Hasher::new();
    for (index, expected) in manifest.chunks.iter().enumerate() {
        let length = (manifest.size - index as u64 * CHUNK as u64).min(CHUNK as u64) as usize;
        file.read_exact(&mut buffer[..length])?;
        ensure!(
            Id(*blake3::hash(&buffer[..length]).as_bytes()) == *expected,
            "destination range mismatch"
        );
        content.update(&buffer[..length]);
    }
    ensure!(
        Id(*content.finalize().as_bytes()) == manifest.id,
        "destination content mismatch"
    );
    Ok(())
}

pub async fn copy_destination(
    store: &Store,
    hash: Hash,
    destination: &mut std::fs::File,
    manifest: &Manifest,
) -> Result<()> {
    let mut reader = store.reader(hash);
    let mut file = tokio::fs::File::from_std(destination.try_clone()?);
    tokio::io::copy(&mut reader, &mut file).await?;
    file.sync_all().await?;
    verify_file(destination, manifest)?;
    Ok(())
}

pub async fn compare(fixture: &Fixture, connection: &Connection, hash: Hash) -> Result<()> {
    compare_samples(fixture, connection, hash, 4, None).await
}

pub async fn compare_samples(
    fixture: &Fixture,
    connection: &Connection,
    hash: Hash,
    samples: usize,
    netem: Option<&super::transfer::Netem>,
) -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut protocol = Vec::with_capacity(samples);
    let mut blobs = Vec::with_capacity(samples);
    let mut wire = Vec::with_capacity(samples);
    let mut drops = [0u64; 2];
    // Export/provider insertion and QUIC handshakes are excluded for both paths.
    // A discarded pair warms each implementation and the same source material.
    for round in 0..=samples {
        let store = FsStore::load(root.path().join(format!("round-{round}"))).await?;
        let mut blob_file = tempfile::tempfile()?;
        let mut protocol_file = tempfile::tempfile()?;
        for is_blobs in [round % 2 == 0, round % 2 != 0] {
            let before = netem.map(|profile| profile.snapshot()).transpose()?;
            let started = Instant::now();
            let read_bytes = if is_blobs {
                let stats = store.remote().fetch(connection.clone(), hash).await?;
                copy_destination(&store, hash, &mut blob_file, &fixture.manifest).await?;
                ensure!(
                    stats.payload_bytes_read == fixture.manifest.size,
                    "cached blobs must not replace network transfer"
                );
                stats.total_bytes_read()
            } else {
                fixture
                    .client
                    .download_artifact(&fixture.manifest, &mut protocol_file)
                    .await?;
                0
            };
            let elapsed = started.elapsed().as_secs_f64();
            // The product method verifies chunks and the final digest, then syncs.
            // This extra assertion is outside its timing; blobs verifies its file above.
            if !is_blobs {
                verify_file(&mut protocol_file, &fixture.manifest)?;
            }
            let counters = match (netem, before) {
                (Some(profile), Some(before)) => Some(profile.snapshot()?.since(before)?),
                _ => None,
            };
            let path = if is_blobs {
                "blobs"
            } else {
                "download_artifact"
            };
            println!(
                "phase={} sample={round} path={path} bytes={} elapsed_ms={:.3} mib_per_s={:.3} digest={} verified=true",
                if round == 0 { "warmup" } else { "measured" },
                fixture.manifest.size,
                elapsed * 1000.0,
                fixture.manifest.size as f64 / (1024.0 * 1024.0) / elapsed,
                hash,
            );
            if let Some(counters) = counters {
                ensure!(
                    counters.bytes >= fixture.manifest.size && counters.packets > 0,
                    "{path} bypassed netem or did not transfer the complete recording"
                );
                println!(
                    "netem sample={round} path={path} ip_bytes={} packets={} drops={}",
                    counters.bytes, counters.packets, counters.drops,
                );
                if round != 0 {
                    drops[usize::from(is_blobs)] += counters.drops;
                }
            }
            if round != 0 {
                if is_blobs {
                    blobs.push(elapsed * 1000.0);
                    wire.push(read_bytes);
                } else {
                    protocol.push(elapsed * 1000.0);
                }
            }
        }
        store.shutdown().await?;
    }
    if netem.is_some() {
        ensure!(
            drops.iter().all(|count| *count > 0),
            "packet loss was not observed on both measured paths; no impaired result is valid"
        );
        println!(
            "impairment_verified=true download_artifact_drops={} blobs_drops={}",
            drops[0], drops[1]
        );
    }
    blobs.sort_by(f64::total_cmp);
    protocol.sort_by(f64::total_cmp);
    wire.sort_unstable();
    let median = |values: &[f64]| {
        let middle = values.len() / 2;
        if values.len() % 2 == 0 {
            (values[middle - 1] + values[middle]) / 2.0
        } else {
            values[middle]
        }
    };
    println!(
        "matched_warm bytes={} samples={samples} blobs_median_ms={:.3} download_artifact_median_ms={:.3} blobs_protocol_read_bytes={}",
        fixture.manifest.size,
        median(&blobs),
        median(&protocol),
        wire[samples / 2]
    );
    println!(
        "measurement: alternating order; fresh disk stores and empty file destinations; source pages and QUIC connections warm; store/file creation and counter reads excluded; destination sync and integrity included"
    );
    println!(
        "tradeoffs: blobs pipelines verified Bao ranges and resumes its disk store; exporting to a separate file adds a copy, disk use, and destination verification; download_artifact uses one verified request per 64-KiB chunk and writes directly into the resumable destination"
    );
    println!(
        "limits: one recording, private IPv4 loopback; not an Internet or filesystem durability benchmark; provider per-leaf authorization included; netem counters cover IP traffic including ACKs, retries, and control packets, not protocol payload alone"
    );
    Ok(())
}
