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
    let root = tempfile::tempdir()?;
    let mut protocol = Vec::new();
    let mut blobs = Vec::new();
    let mut wire = Vec::new();
    // Both paths start warm: export/provider insertion and QUIC handshakes are excluded.
    // A discarded pair also warms each transfer implementation and the same source material.
    for round in 0..5 {
        let store = FsStore::load(root.path().join(format!("round-{round}"))).await?;
        let mut blob_file = tempfile::tempfile()?;
        let mut protocol_file = tempfile::tempfile()?;
        let mut blob_elapsed = None;
        let mut protocol_elapsed = None;
        let mut read_bytes = 0;
        for blob_first in [round % 2 == 0, round % 2 != 0] {
            if blob_first {
                let started = Instant::now();
                let stats = store.remote().fetch(connection.clone(), hash).await?;
                copy_destination(&store, hash, &mut blob_file, &fixture.manifest).await?;
                blob_elapsed = Some(started.elapsed());
                read_bytes = stats.total_bytes_read();
                ensure!(
                    stats.payload_bytes_read == fixture.manifest.size,
                    "cached blobs must not replace network transfer"
                );
            } else {
                let started = Instant::now();
                fixture
                    .client
                    .download_artifact(&fixture.manifest, &mut protocol_file)
                    .await?;
                protocol_elapsed = Some(started.elapsed());
                // The product method already verifies each chunk and final digest, then syncs.
                verify_file(&mut protocol_file, &fixture.manifest)?;
            }
        }
        if round != 0 {
            blobs.push(blob_elapsed.unwrap().as_secs_f64() * 1000.0);
            protocol.push(protocol_elapsed.unwrap().as_secs_f64() * 1000.0);
            wire.push(read_bytes);
        }
        store.shutdown().await?;
    }
    blobs.sort_by(f64::total_cmp);
    protocol.sort_by(f64::total_cmp);
    wire.sort_unstable();
    let median = |values: &[f64]| (values[1] + values[2]) / 2.0;
    println!(
        "matched_warm bytes={} samples=4 blobs_median_ms={:.3} download_artifact_median_ms={:.3} blobs_protocol_read_bytes={}",
        fixture.manifest.size,
        median(&blobs),
        median(&protocol),
        wire[2]
    );
    println!(
        "measurement: alternating order; fresh disk stores and empty file destinations; source pages and QUIC connections warm; store/file creation excluded; destination sync and integrity included; no protocol-baseline wire-byte counter"
    );
    println!(
        "tradeoffs: blobs pipelines verified Bao ranges and resumes its disk store; exporting to a separate file adds a copy, disk use, and destination verification; download_artifact uses one verified request per 64-KiB chunk and writes directly into the resumable destination"
    );
    println!(
        "limits: private IPv4 loopback, one recording, four measured pairs; not an Internet throughput or filesystem durability benchmark; provider per-leaf authorization overhead included"
    );
    Ok(())
}
