#[path = "blobs/bench.rs"]
mod bench;
#[path = "blobs/fixture.rs"]
mod fixture;
#[path = "blobs/gate.rs"]
mod gate;
#[path = "blobs/transfer.rs"]
mod transfer;

use anyhow::{Result, ensure};
use futures_util::StreamExt;
use iroh::{SecretKey, endpoint::Connection, protocol::Router};
use iroh_blobs::{BlobsProtocol, Hash, api::Store, protocol::GetRequest, store::fs::FsStore};
use terminal_engine_iroh_lab::{address, endpoint};
use terminal_engine_remote::{Access, device::Grant};

async fn denied(
    store: &Store,
    connection: &Connection,
    request: GetRequest,
    gate: &gate::Gate,
    label: &str,
) -> Result<()> {
    let before = gate.sent();
    ensure!(
        store
            .remote()
            .execute_get(connection.clone(), request)
            .await
            .is_err(),
        "{label} was accepted"
    );
    ensure!(gate.sent() == before, "{label} emitted payload");
    println!("privacy_denied={label}");
    Ok(())
}

async fn exercise() -> Result<()> {
    let fixture = fixture::Fixture::new().await?;
    let root = tempfile::tempdir()?;
    let provider = FsStore::load(root.path().join("provider")).await?;
    let material = provider.add_path(fixture.material.path()).await?;
    let hash = material.hash;
    ensure!(
        hash.as_bytes() == &fixture.manifest.id.0,
        "terminal export identity changed"
    );
    // This object exists in the provider store but is not an authorized terminal export.
    let unrelated = provider.add_slice(b"unregistered private material").await?;
    let provider_key = SecretKey::generate();
    let client_key = SecretKey::generate();
    let rogue_key = SecretKey::generate();
    let stranger_key = SecretKey::generate();
    let provider_endpoint = endpoint(
        provider_key.clone(),
        [client_key.public(), rogue_key.public()],
    )
    .await?;
    let receiver_endpoint = endpoint(client_key.clone(), [provider_key.public()]).await?;
    let rogue_endpoint = endpoint(rogue_key, [provider_key.public()]).await?;
    let stranger_endpoint = endpoint(stranger_key, [provider_key.public()]).await?;
    let provider_addr = address(&provider_endpoint);
    let gate = gate::Gate::new(
        client_key.public(),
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
    let mut connection = receiver_endpoint
        .connect(provider_addr.clone(), iroh_blobs::ALPN)
        .await?;
    let negative = FsStore::load(root.path().join("negatives")).await?;

    denied(
        &negative,
        &connection,
        GetRequest::blob(unrelated.hash),
        &gate,
        "stored-hash-without-export-binding",
    )
    .await?;
    denied(
        &negative,
        &connection,
        GetRequest::blob(Hash::new(b"absent")),
        &gate,
        "absent-hash",
    )
    .await?;
    denied(
        &negative,
        &connection,
        GetRequest::all(hash),
        &gate,
        "collection-child-bypass",
    )
    .await?;
    let observations = negative.remote().observe(
        connection.clone(),
        iroh_blobs::protocol::ObserveRequest::new(hash),
    );
    futures_util::pin_mut!(observations);
    ensure!(
        observations
            .next()
            .await
            .is_some_and(|result| result.is_err()),
        "unauthorized observe disclosed availability"
    );
    println!("privacy_denied=availability-observe");
    for (label, grant) in [
        (
            "history-disabled",
            Grant {
                access: Access::READ_ONLY,
                ..fixture.grant.clone()
            },
        ),
        (
            "wrong-session",
            Grant {
                session: Some(fixture.other_session),
                ..fixture.grant.clone()
            },
        ),
        (
            "expired-real-grant",
            Grant {
                expires: Some(terminal_engine_remote::device::now()),
                ..fixture.grant.clone()
            },
        ),
    ] {
        gate.replace(Some(grant));
        denied(&negative, &connection, GetRequest::blob(hash), &gate, label).await?;
    }
    gate.replace(Some(fixture.grant.clone()));
    // A transport-allowlisted peer still has no provider authorization.
    match rogue_endpoint
        .connect(provider_addr.clone(), iroh_blobs::ALPN)
        .await
    {
        Ok(rogue) => {
            denied(
                &negative,
                &rogue,
                GetRequest::blob(hash),
                &gate,
                "wrong-authenticated-peer",
            )
            .await?;
            rogue.close(0u32.into(), b"negative complete");
        }
        Err(_) => println!("privacy_denied=wrong-authenticated-peer"),
    }
    // A completely unapproved identity fails the endpoint's authenticated handshake hook.
    match stranger_endpoint
        .connect(provider_addr.clone(), iroh_blobs::ALPN)
        .await
    {
        Err(_) => println!("privacy_denied=unapproved-transport-peer"),
        Ok(stranger) => {
            ensure!(
                negative
                    .remote()
                    .execute_get(stranger.clone(), GetRequest::blob(hash))
                    .await
                    .is_err(),
                "unapproved peer read export"
            );
            stranger.close(0u32.into(), b"negative complete");
            println!("privacy_denied=unapproved-transport-peer");
        }
    }

    let partial_path = root.path().join("interrupted");
    let partial = FsStore::load(&partial_path).await?;
    let barrier = gate.barrier();
    let partial_clone: Store = partial.clone().into();
    let interrupted_connection = connection.clone();
    let interrupted = tokio::spawn(async move {
        partial_clone
            .remote()
            .fetch(interrupted_connection, hash)
            .await
    });
    barrier.reached.notified().await;
    // A queued QUIC write does not prove the receiver has verified a prefix.
    // The store subscription starts with the current ranges, then reports changes.
    {
        let mut verified = partial.blobs().observe(hash).stream().await?;
        loop {
            let Some(state) = verified.next().await else {
                anyhow::bail!("store closed before verifying the prefix");
            };
            if !state.ranges.is_empty() {
                break;
            }
        }
    }
    gate.replace(None);
    let stopped_at = gate.sent();
    barrier.release.add_permits(1);
    ensure!(
        interrupted.await?.is_err(),
        "revoked in-flight transfer completed"
    );
    ensure!(
        gate.sent() == stopped_at,
        "provider admitted more payload after revoke barrier"
    );
    let partial_bytes = partial.remote().local(hash).await?.local_bytes();
    ensure!(
        partial_bytes > 0 && partial_bytes < fixture.manifest.size,
        "interruption must preserve a verified partial prefix"
    );
    denied(
        &negative,
        &connection,
        GetRequest::blob(hash),
        &gate,
        "revoked-existing-connection",
    )
    .await?;
    connection.close(0u32.into(), b"interrupted link");
    connection = receiver_endpoint
        .connect(provider_addr.clone(), iroh_blobs::ALPN)
        .await?;
    denied(
        &negative,
        &connection,
        GetRequest::blob(hash),
        &gate,
        "revoked-reconnect",
    )
    .await?;
    partial.shutdown().await?;
    drop(partial);

    // Reload the actual disk store, rather than relying on a task's in-memory prefix.
    let resumed = FsStore::load(&partial_path).await?;
    ensure!(
        resumed.remote().local(hash).await?.local_bytes() == partial_bytes,
        "verified partial did not persist"
    );
    gate.replace(Some(fixture.grant.clone()));
    let stats = resumed.remote().fetch(connection.clone(), hash).await?;
    ensure!(
        stats.payload_bytes_read > 0 && stats.payload_bytes_read < fixture.manifest.size,
        "resume fetched the entire object or no network data"
    );
    ensure!(
        partial_bytes + stats.payload_bytes_read == fixture.manifest.size,
        "resume range accounting mismatch"
    );
    let mut destination = tempfile::tempfile()?;
    bench::copy_destination(&resumed, hash, &mut destination, &fixture.manifest).await?;
    println!(
        "revoke_resume bytes={} persisted_verified_bytes={} resumed_payload_bytes={} resumed_protocol_bytes={} barrier=provider-leaf-ack",
        fixture.manifest.size,
        partial_bytes,
        stats.payload_bytes_read,
        stats.total_bytes_read()
    );
    println!(
        "authorization=authenticated-peer+host-owned-session-hash-binding+real-device-grant-history+exclusive-expiry; revoke-generation-invalidates-existing-requests; bytes-already-sent-cannot-be-recalled"
    );
    #[cfg(feature = "directory")]
    {
        // Docs still uses Blobs 0.103. Verify its decoder against the 0.105 provider.
        let docs_store = iroh_docs_blobs::store::fs::FsStore::load(root.path().join("docs-compatible"))
            .await?;
        let docs_hash = iroh_docs_blobs::Hash::from(*hash.as_bytes());
        let stats = docs_store.remote().fetch(connection.clone(), docs_hash).await?;
        ensure!(
            stats.payload_bytes_read == fixture.manifest.size,
            "Docs-compatible transfer did not fetch the complete recording"
        );
        let mut destination = tempfile::tempfile()?;
        let mut reader = docs_store.reader(docs_hash);
        let mut file = tokio::fs::File::from_std(destination.try_clone()?);
        tokio::io::copy(&mut reader, &mut file).await?;
        file.sync_all().await?;
        bench::verify_file(&mut destination, &fixture.manifest)?;
        docs_store.shutdown().await?;
        println!("docs_blobs_compatibility provider=0.105 receiver=0.103 verified=true");
    }

    bench::compare(&fixture, &connection, hash).await?;
    connection.close(0u32.into(), b"lab finished");
    resumed.shutdown().await?;
    negative.shutdown().await?;
    router.shutdown().await?;
    event_task.abort();
    let _ = event_task.await;
    receiver_endpoint.close().await;
    rogue_endpoint.close().await;
    stranger_endpoint.close().await;
    fixture.close().await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => {
            // A deadline bounds protocol failures, not state discovery.
            tokio::time::timeout(std::time::Duration::from_secs(25), exercise()).await?
        }
        [arg] if arg == "--benchmark" => {
            tokio::time::timeout(std::time::Duration::from_secs(45), transfer::run()).await?
        }
        [arg] if arg == "--help" || arg == "-h" => {
            println!("Usage: blobs [--benchmark]");
            println!("Default: privacy, revoke, resume, and private loopback comparison.");
            println!("Impaired benchmark: scripts/iroh-lab/transfer-bench.sh /path/to/blobs");
            Ok(())
        }
        _ => anyhow::bail!("unknown arguments; use --help"),
    }
}
