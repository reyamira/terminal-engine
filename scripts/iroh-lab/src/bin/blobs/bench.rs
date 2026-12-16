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
    const PATHS: [&str; 3] = ["download_artifact", "blobs_fs", "download_artifact_blobs"];
    let mut timings = PATHS.map(|_| Vec::with_capacity(samples));
    let mut drops = [0u64; 3];
    // Rotate which path runs first. Provider setup, QUIC handshakes and the
    // discarded warmup are outside the measured samples for all three paths.
    for round in 0..=samples {
        let store = FsStore::load(root.path().join(format!("round-{round}"))).await?;
        for index in 0..PATHS.len() {
            let slot = (round + index) % PATHS.len();
            let path = PATHS[slot];
            let mut file = tempfile::tempfile()?;
            let before = netem.map(|profile| profile.snapshot()).transpose()?;
            let started = Instant::now();
            match slot {
                0 => {
                    fixture
                        .client
                        .download_artifact(&fixture.manifest, &mut file)
                        .await?
                }
                1 => {
                    let stats = store.remote().fetch(connection.clone(), hash).await?;
                    copy_destination(&store, hash, &mut file, &fixture.manifest).await?;
                    ensure!(
                        stats.payload_bytes_read == fixture.manifest.size,
                        "cached blobs must not replace network transfer"
                    );
                }
                _ => {
                    fixture
                        .client
                        .download_artifact_blobs(&fixture.manifest, &mut file)
                        .await?
                }
            }
            let elapsed = started.elapsed().as_secs_f64();
            // Each product method already verifies and syncs the file.
            if slot != 1 {
                verify_file(&mut file, &fixture.manifest)?;
            }
            let counters = match (netem, before) {
                (Some(profile), Some(before)) => Some(profile.snapshot()?.since(before)?),
                _ => None,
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
                    drops[slot] += counters.drops;
                }
            }
            if round != 0 {
                timings[slot].push(elapsed * 1000.0);
            }
        }
        store.shutdown().await?;
    }
    if netem.is_some() {
        ensure!(
            drops.iter().all(|count| *count > 0),
            "packet loss was not observed on every measured path; no impaired result is valid"
        );
        println!(
            "impairment_verified=true download_artifact_drops={} blobs_fs_drops={} download_artifact_blobs_drops={}",
            drops[0], drops[1], drops[2]
        );
    }
    for times in &mut timings {
        times.sort_by(f64::total_cmp);
    }
    let median = |values: &[f64]| {
        let middle = values.len() / 2;
        if values.len() % 2 == 0 {
            (values[middle - 1] + values[middle]) / 2.0
        } else {
            values[middle]
        }
    };
    println!(
        "matched_warm bytes={} samples={samples} download_artifact_median_ms={:.3} blobs_fs_median_ms={:.3} download_artifact_blobs_median_ms={:.3}",
        fixture.manifest.size,
        median(&timings[0]),
        median(&timings[1]),
        median(&timings[2])
    );
    println!(
        "measurement: rotated order; empty destinations; source pages and QUIC connections warm; store/file creation and counter reads excluded; destination sync and integrity included"
    );
    println!(
        "tradeoffs: blobs_fs uses a fresh filesystem store plus destination copy; download_artifact requests each 64-KiB chunk; download_artifact_blobs streams missing ranges into the resumable destination"
    );
    println!(
        "limits: one recording, private IPv4 loopback; not an Internet or filesystem durability benchmark; netem counters cover IP traffic including ACKs, retries, and control packets, not protocol payload alone"
    );
    Ok(())
}
