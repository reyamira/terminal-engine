#[path = "directory/catalog.rs"]
mod catalog;
#[path = "directory/peer.rs"]
mod peer;

use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use futures_util::TryStreamExt;
use iroh::{Endpoint, SecretKey};
use iroh_docs::{
    Capability,
    api::protocol::{AddrInfoOptions, ShareMode},
};
use iroh_gossip::TopicId;
use terminal_engine_iroh_lab::{address, endpoint, terminal_endpoint};
use terminal_engine_remote::{
    Access, Capture, Client, Host, Request, Response, Server, device::Grant,
};

use catalog::{Catalog, SignedCatalog, View};
use peer::{HINT, KEY, Peer};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("Unix clock")
        .as_secs()
}

#[tokio::main]
async fn main() -> Result<()> {
    let source_key = SecretKey::generate();
    let replica_key = SecretKey::generate();
    let host_key = SecretKey::generate();
    let outsider_key = SecretKey::generate();
    let source_state = tempfile::tempdir()?;
    let replica_state = tempfile::tempdir()?;
    let source = Peer::start(
        source_key.clone(),
        vec![replica_key.public(), host_key.public()],
        source_state.path(),
    )
    .await?;
    let mut replica = Some(
        Peer::start(
            replica_key.clone(),
            vec![source_key.public(), host_key.public()],
            replica_state.path(),
        )
        .await?,
    );
    let outsider = endpoint(outsider_key, [source_key.public(), replica_key.public()]).await?;
    let host_endpoint = terminal_endpoint(
        host_key.clone(),
        [source_key.public(), replica_key.public()],
    )
    .await?;
    // This is a real PTY host. Its contents and command must never enter the catalog.
    let host = Host::from_commands(
        &[vec![
            "/bin/sh".into(),
            "-c".into(),
            "printf 'PRIVATE_TERMINAL_CONTENT'; read hold".into(),
        ]],
        Capture::default(),
    )?;
    let (pair, _pairs) = tokio::sync::mpsc::channel(1);
    let server = Server::on_endpoint(
        host_endpoint.clone(),
        host,
        HashMap::from([(
            source_key.public(),
            Grant {
                access: Access::READ_ONLY,
                session: None,
                expires: None,
            },
        )]),
        None,
        pair,
    );
    let client = Client::connect_on(source.endpoint.clone(), address(&host_endpoint)).await?;
    let result = scenario(
        &source,
        &mut replica,
        replica_state.path(),
        &replica_key,
        &host_key,
        &host_endpoint,
        &client,
        &outsider,
    )
    .await;
    client.close().await;
    server.shutdown().await;
    host_endpoint.close().await;
    outsider.close().await;
    let replica_shutdown = if let Some(replica) = replica.take() {
        replica.shutdown().await
    } else {
        Ok(())
    };
    let source_shutdown = source.shutdown().await;
    source_state.close()?;
    replica_state.close()?;
    result?;
    replica_shutdown?;
    source_shutdown?;
    println!(
        "directory: host-signed opt-in catalog; read-only sync; offline catchup; advisory hints; privacy; stale/replay rejection; outsider refusal; cleanup: passed"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn scenario(
    source: &Peer,
    replica_slot: &mut Option<Peer>,
    replica_path: &std::path::Path,
    replica_key: &SecretKey,
    host_key: &SecretKey,
    host_endpoint: &Endpoint,
    client: &Client,
    outsider: &Endpoint,
) -> Result<()> {
    let Response::Sessions(sessions) = client.call(Request::List).await? else {
        anyhow::bail!("host did not return sessions")
    };
    ensure!(sessions.len() == 1, "expected the real hosted session");
    let first = SignedCatalog::sign(
        host_key,
        Catalog {
            device: host_key.public(),
            sessions: sessions.iter().map(ToString::to_string).collect(),
            revision: 1,
            expires: now() + 120,
        },
    )?;
    catalog::assert_policy(host_key, &first, now())?;
    let forbidden = [
        "PRIVATE_TERMINAL_CONTENT".to_owned(),
        "read hold".to_owned(),
        serde_json::to_string(&host_key.to_bytes())?,
        serde_json::to_string(&source.endpoint.secret_key().to_bytes())?,
        host_endpoint.bound_sockets()[0].to_string(),
    ];
    catalog::assert_private(&serde_json::to_vec(&first)?, &forbidden)?;
    let source_doc = source.docs.create().await?;
    let author = source.docs.author_create().await?;
    ensure!(
        peer::publish(&source_doc, author, &first, false)
            .await?
            .is_none()
    );
    ensure!(
        source_doc.get_exact(author, KEY, false).await?.is_none(),
        "default published without consent"
    );
    let mut ticket = source_doc
        .share(ShareMode::Read, AddrInfoOptions::Id)
        .await?;
    ensure!(matches!(&ticket.capability, Capability::Read(_)));
    // Routing and capabilities are passed privately, never stored in the catalog.
    ticket.nodes = vec![address(&source.endpoint)];
    let replica = replica_slot.as_ref().expect("replica started");
    let (replica_doc, mut events) = replica.docs.import_and_subscribe(ticket.clone()).await?;
    source_doc
        .start_sync(vec![address(&replica.endpoint)])
        .await?;
    let topic = TopicId::from_bytes(SecretKey::generate().to_bytes());
    let source_topic = source.gossip.subscribe(topic, vec![]).await?;
    let mut replica_topic = replica
        .gossip
        .subscribe(topic, vec![source.endpoint.id()])
        .await?;
    tokio::time::timeout(Duration::from_secs(5), replica_topic.joined())
        .await
        .context("hint topic join deadline")??;
    let (hint_sender, _source_hints) = source_topic.split();
    let (_replica_sender, mut hints) = replica_topic.split();
    // Both subscriptions exist before this write and the first condition check.
    peer::publish(&source_doc, author, &first, true)
        .await?
        .context("explicit opt-in")?;
    hint_sender.broadcast(HINT.into()).await?;
    peer::receive_hint(&mut hints, HINT).await?;
    let received =
        peer::wait_catalog(replica, &replica_doc, author, 1, &mut events, &mut hints).await?;
    let mut view = View::default();
    ensure!(view.accept(received.clone(), host_key.public(), now())?);
    ensure!(view.current(now()).expect("fresh").sessions == first.catalog.sessions);
    let replica_author = replica.docs.author_create().await?;
    ensure!(
        replica_doc
            .set_bytes(replica_author, KEY, b"unauthorized".as_slice())
            .await
            .is_err(),
        "read-only replica wrote"
    );
    ensure!(
        replica_doc
            .share(ShareMode::Write, AddrInfoOptions::Id)
            .await
            .is_err(),
        "read capability escalated"
    );
    // Knowing the device/session IDs gives no terminal grant.
    ensure!(
        Client::connect_on(replica.endpoint.clone(), address(host_endpoint))
            .await
            .is_err(),
        "directory granted terminal access"
    );
    peer::assert_outsider(outsider, &source.endpoint).await?;
    peer::assert_outsider(outsider, &replica.endpoint).await?;
    // Invalid and stale hints cannot install data. The fresh local catalog wins.
    let false_hint = b"catalog-changed:revision=999999";
    hint_sender.broadcast(false_hint.as_slice().into()).await?;
    peer::receive_hint(&mut hints, false_hint).await?;
    let after_hint = peer::read(replica, &replica_doc, author)
        .await?
        .context("catalog retained")?;
    ensure!(!view.accept(after_hint, host_key.public(), now())?);
    ensure!(view.current(now()).expect("fresh").revision == 1);
    source_doc.leave().await?;
    replica_doc.leave().await?;
    drop(events);
    drop(hints);
    drop(_replica_sender);
    replica_doc.close().await?;
    replica_slot.take().expect("replica").shutdown().await?;
    // The replica endpoint is now closed. Publish while it cannot receive anything.
    let mut second = first.catalog.clone();
    second.revision = 2;
    second.sessions.clear();
    let second = SignedCatalog::sign(host_key, second)?;
    peer::publish(&source_doc, author, &second, true).await?;
    ensure!(
        view.current(now()).expect("cached").revision == 1,
        "offline view changed"
    );
    *replica_slot = Some(
        Peer::start(
            replica_key.clone(),
            vec![source.endpoint.id(), host_key.public()],
            replica_path,
        )
        .await?,
    );
    let replica = replica_slot.as_ref().expect("replica restarted");
    let replica_doc = replica
        .docs
        .open(source_doc.id())
        .await?
        .context("durable read replica")?;
    let mut events = replica_doc.subscribe().await?;
    let replica_topic = replica
        .gossip
        .subscribe(topic, vec![source.endpoint.id()])
        .await?;
    let (_sender, mut hints) = replica_topic.split();
    let cached = peer::read(replica, &replica_doc, author)
        .await?
        .context("offline cache")?;
    ensure!(
        cached.catalog.revision == 1,
        "offline replica received publication"
    );
    // Reconnect only after subscriptions and the offline cache check.
    source_doc
        .start_sync(vec![address(&replica.endpoint)])
        .await?;
    replica_doc
        .start_sync(vec![address(&source.endpoint)])
        .await?;
    let caught_up =
        peer::wait_catalog(replica, &replica_doc, author, 2, &mut events, &mut hints).await?;
    ensure!(view.accept(caught_up.clone(), host_key.public(), now())?);
    ensure!(view.current(now()).expect("caught up").revision == 2);
    ensure!(
        caught_up.catalog.sessions.is_empty(),
        "withdrawn session still listed"
    );
    ensure!(
        view.accept(received, host_key.public(), now()).is_err(),
        "stale replay overwrote catchup"
    );
    catalog::assert_private(&serde_json::to_vec(&caught_up)?, &forbidden)?;
    // A queued notification is not needed when current state already satisfies the condition.
    let ready =
        peer::wait_catalog(replica, &replica_doc, author, 2, &mut events, &mut hints).await?;
    ensure!(ready.catalog.revision == 2);
    // Opt-out removes the public entry. The retained view still expires independently.
    source_doc.del(author, KEY).await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if replica_doc.get_exact(author, KEY, false).await?.is_none() {
                break Ok::<_, anyhow::Error>(());
            }
            events
                .try_next()
                .await?
                .context("event stream closed before opt-out")?;
        }
    })
    .await
    .context("opt-out sync deadline")??;
    ensure!(view.current(first.catalog.expires).is_none());
    replica_doc.leave().await?;
    source_doc.leave().await?;
    replica_doc.close().await?;
    source_doc.close().await?;
    Ok(())
}
