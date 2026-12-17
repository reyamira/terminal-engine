use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use futures_util::{Stream, TryStreamExt};
use iroh::{Endpoint, EndpointId, SecretKey, protocol::Router};
use iroh_docs::{AuthorId, api::Doc, engine::LiveEvent, protocol::Docs};
use iroh_docs_blobs::{BlobsProtocol, api::blobs::BlobStatus, store::fs::FsStore};
use iroh_gossip::{api::GossipReceiver, net::Gossip};
use terminal_engine_iroh_lab::{address, endpoint};

use super::catalog::SignedCatalog;

pub const KEY: &[u8] = b"catalog/v1";
pub const HINT: &[u8] = b"catalog-changed";

pub struct Peer {
    pub endpoint: Endpoint,
    pub blobs: FsStore,
    pub gossip: Gossip,
    pub docs: Docs,
    router: Router,
}

impl Peer {
    pub async fn start(key: SecretKey, allowed: Vec<EndpointId>, state: &Path) -> Result<Self> {
        let endpoint = endpoint(key, allowed).await?;
        let gossip = Gossip::builder().spawn(endpoint.clone());
        // Keep directory objects separate from recordings and general file transfers.
        let blobs = FsStore::load(state.join("catalog-blobs")).await?;
        let docs = Docs::persistent(state.to_owned())
            .spawn(endpoint.clone(), (*blobs).clone(), gossip.clone())
            .await?;
        let router = Router::builder(endpoint.clone())
            .accept(iroh_docs_blobs::ALPN, BlobsProtocol::new(&blobs, None))
            .accept(iroh_gossip::ALPN, gossip.clone())
            .accept(iroh_docs::ALPN, docs.clone())
            .spawn();
        Ok(Self {
            endpoint,
            blobs,
            gossip,
            docs,
            router,
        })
    }

    pub async fn shutdown(self) -> Result<()> {
        self.router.shutdown().await?;
        self.endpoint.close().await;
        Ok(())
    }
}

pub async fn publish(
    doc: &Doc,
    author: AuthorId,
    signed: &SignedCatalog,
    opted_in: bool,
) -> Result<Option<iroh_docs_blobs::Hash>> {
    if !opted_in {
        return Ok(None);
    }
    Ok(Some(
        doc.set_bytes(author, KEY, serde_json::to_vec(signed)?)
            .await?,
    ))
}

pub async fn read(peer: &Peer, doc: &Doc, author: AuthorId) -> Result<Option<SignedCatalog>> {
    let Some(entry) = doc.get_exact(author, KEY, false).await? else {
        return Ok(None);
    };
    // A sync event is not proof that the corresponding blob download succeeded.
    if !matches!(
        peer.blobs.blobs().status(entry.content_hash()).await?,
        BlobStatus::Complete { .. }
    ) {
        return Ok(None);
    }
    ensure!(
        entry.content_len() <= 16 * 1024,
        "catalog exceeds the local size limit"
    );
    let bytes = peer.blobs.blobs().get_bytes(entry.content_hash()).await?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

/// Callers create both subscriptions before they publish or check state.
/// All events, including lag and neighbor loss, merely cause a fresh local read.
pub async fn wait_catalog(
    peer: &Peer,
    doc: &Doc,
    author: AuthorId,
    revision: u64,
    events: &mut (impl Stream<Item = Result<LiveEvent>> + Unpin),
    hints: &mut GossipReceiver,
) -> Result<SignedCatalog> {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(signed) = read(peer, doc, author).await? {
                if signed.catalog.revision >= revision {
                    return Ok(signed);
                }
            }
            tokio::select! {
                event = events.try_next() => {
                    event?.context("document event stream closed")?;
                }
                hint = hints.try_next() => {
                    hint?.context("gossip event stream closed")?;
                }
            }
        }
    })
    .await
    .context("directory sync deadline")?
}

pub async fn receive_hint(hints: &mut GossipReceiver, expected: &[u8]) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = hints.try_next().await? {
            if let iroh_gossip::api::Event::Received(message) = event {
                if message.content.as_ref() == expected {
                    return Ok(());
                }
            }
        }
        bail!("hint stream closed")
    })
    .await
    .context("gossip hint deadline")?
}

/// The outsider is allowed to dial. Target endpoint hooks must reject its identity,
/// even when it knows the namespace, topic, content hash, and direct socket.
pub async fn assert_outsider(outsider: &Endpoint, target: &Endpoint) -> Result<()> {
    for alpn in [iroh_gossip::ALPN, iroh_docs::ALPN, iroh_docs_blobs::ALPN] {
        tokio::time::timeout(Duration::from_secs(3), async {
            if let Ok(connection) = outsider.connect(address(target), alpn).await {
                connection.closed().await;
            }
        })
        .await
        .context("outsider was not promptly refused")?;
    }
    Ok(())
}
