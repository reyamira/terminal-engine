//! Explicit, event-driven synchronization of one workspace with one approved peer.
//! The caller owns the dedicated endpoint, store, cancellation, and baseline persistence.

use super::{Conflict, Limits, Reconcile, Snapshot, Store, invalid};
use crate::{EndpointAddr, EndpointId, Error, Result};
use iroh::{
    Endpoint,
    endpoint::{Connection, Incoming, RecvStream, SendStream},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

pub const ALPN: &[u8] = b"terminal-engine/workspace-sync/1";
const DEADLINE: Duration = Duration::from_secs(15);
const READY: u8 = 1;

/// All three versions survive a conflict. No conflicting import changes the catalog.
#[derive(Debug)]
#[non_exhaustive]
pub struct Conflicts {
    pub common: Snapshot,
    pub local: Snapshot,
    pub incoming: Snapshot,
    pub fields: Vec<Conflict>,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Stopped {
    Cancelled,
    Conflicts(Conflicts),
}

/// Approval covers all metadata and membership for this stable workspace ID.
/// It never authorizes terminal access, imports grants, or discovers other peers.
pub struct Sync {
    peer: EndpointId,
    common: Arc<Snapshot>,
    digest: blake3::Hash,
    confirmed: watch::Sender<Arc<Snapshot>>,
    limits: Limits,
}

impl Sync {
    pub fn new(peer: EndpointId, common: Snapshot, limits: Limits) -> Result<Self> {
        let digest = blake3::hash(&common.to_bytes(limits)?);
        let common = Arc::new(common);
        let (confirmed, _) = watch::channel(common.clone());
        Ok(Self {
            peer,
            common,
            digest,
            confirmed,
            limits,
        })
    }

    /// Last mutually acknowledged baseline, including after cancellation or error.
    pub fn common(&self) -> &Snapshot {
        &self.common
    }

    /// Persist confirmed baselines, not catalog revisions or unacknowledged imports.
    /// This watch coalesces notifications; borrow its current value after each change.
    pub fn subscribe_baseline(&self) -> watch::Receiver<Arc<Snapshot>> {
        self.confirmed.subscribe()
    }

    /// Dial only the explicitly approved identity on a dedicated workspace endpoint.
    pub async fn connect(
        &mut self,
        endpoint: &Endpoint,
        address: EndpointAddr,
        store: &Mutex<Store>,
        cancel: &CancellationToken,
    ) -> Result<Stopped> {
        if address.id != self.peer {
            return Err(Error::Denied);
        }
        let connection = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(Stopped::Cancelled),
            result = deadline(async {
                endpoint.connect(address, ALPN).await.map_err(disconnected)
            }) => result?,
        };
        self.run(connection, true, endpoint.id(), store, cancel)
            .await
    }

    /// Authenticate one incoming connection; admission and listener shutdown remain caller-owned.
    pub async fn accept(
        &mut self,
        incoming: Incoming,
        local_owner: EndpointId,
        store: &Mutex<Store>,
        cancel: &CancellationToken,
    ) -> Result<Stopped> {
        let connection = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(Stopped::Cancelled),
            result = deadline(async { incoming.await.map_err(disconnected) }) => result?,
        };
        // The owner must come from the dedicated receiving endpoint, not remote data.
        self.run(connection, false, local_owner, store, cancel)
            .await
    }

    async fn run(
        &mut self,
        connection: Connection,
        initiate: bool,
        local_owner: EndpointId,
        store: &Mutex<Store>,
        cancel: &CancellationToken,
    ) -> Result<Stopped> {
        if connection.alpn() != ALPN || connection.remote_id() != self.peer {
            connection.close(1u32.into(), b"denied");
            return Err(Error::Denied);
        }
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(Stopped::Cancelled),
            result = self.transfer(&connection, initiate, local_owner, store) => result,
        };
        // Close also stops pending reads/writes on cancellation, conflict, or error.
        connection.close(0u32.into(), b"workspace sync stopped");
        result
    }

    async fn transfer(
        &mut self,
        connection: &Connection,
        initiate: bool,
        local_owner: EndpointId,
        store: &Mutex<Store>,
    ) -> Result<Stopped> {
        let (mut tx, mut rx) = deadline(async {
            if initiate {
                connection.open_bi().await.map_err(disconnected)
            } else {
                connection.accept_bi().await.map_err(disconnected)
            }
        })
        .await?;
        let mut changed = store.lock().await.subscribe();
        let mut first = true;
        loop {
            // An initial round verifies the baseline even when neither catalog changed.
            let received_ready = if first {
                first = false;
                false
            } else {
                self.wait_ready(store, &mut changed, &mut rx).await?
            };
            let stopped = deadline(async {
                tx.write_all(&[READY]).await.map_err(disconnected)?;
                if !received_ready {
                    read_ready(&mut rx).await?;
                }
                self.round(&mut tx, &mut rx, local_owner, store).await
            })
            .await?;
            if let Some(conflicts) = stopped {
                // Deliver the retained incoming version before closing this connection.
                // Cleanup failure must not discard an already detected conflict.
                let _ = deadline(async {
                    tx.finish().map_err(disconnected)?;
                    tx.stopped().await.map_err(disconnected)?;
                    Ok(())
                })
                .await;
                return Ok(Stopped::Conflicts(conflicts));
            }
        }
    }

    async fn wait_ready(
        &self,
        store: &Mutex<Store>,
        changed: &mut watch::Receiver<u64>,
        rx: &mut RecvStream,
    ) -> Result<bool> {
        loop {
            // Subscription precedes inspection. Imports equal to the acknowledged
            // baseline and unrelated catalog edits do not initiate another round.
            if store.lock().await.export_workspace(self.common.id())? != *self.common {
                return Ok(false);
            }
            tokio::select! {
                result = changed.changed() => result.map_err(disconnected)?,
                result = read_ready(rx) => { result?; return Ok(true); }
            }
        }
    }

    async fn round(
        &mut self,
        tx: &mut SendStream,
        rx: &mut RecvStream,
        local_owner: EndpointId,
        store: &Mutex<Store>,
    ) -> Result<Option<Conflicts>> {
        // Fail closed before exchanging descriptive data if history differs.
        exchange_digest(tx, rx, self.digest).await?;
        let local = store.lock().await.export_workspace(self.common.id())?;
        let bytes = local.to_bytes(self.limits)?;
        let send = async {
            tx.write_all(&(bytes.len() as u64).to_be_bytes())
                .await
                .map_err(disconnected)?;
            tx.write_all(&bytes).await.map_err(disconnected)
        };
        let receive = async {
            let mut length = [0; 8];
            rx.read_exact(&mut length).await.map_err(disconnected)?;
            let length = u64::from_be_bytes(length);
            if length > self.limits.max_file_bytes {
                return Err(invalid("sync snapshot byte budget exceeded"));
            }
            let mut bytes = vec![0; usize::try_from(length).map_err(invalid)?];
            rx.read_exact(&mut bytes).await.map_err(disconnected)?;
            let incoming = Snapshot::from_bytes(&bytes, self.limits)?;
            if incoming.id() != self.common.id() {
                return Err(invalid("unexpected workspace identity"));
            }
            Ok(incoming)
        };
        let ((), incoming) = tokio::try_join!(send, receive)?;
        drop(bytes);
        let merged = match self.common.merge(&local, &incoming) {
            Ok(merged) => merged,
            Err(fields) => {
                return Ok(Some(Conflicts {
                    common: (*self.common).clone(),
                    local,
                    incoming,
                    fields,
                }));
            }
        };
        let digest = blake3::hash(&merged.to_bytes(self.limits)?);
        {
            let mut store = store.lock().await;
            // Edits made during transport participate in a second three-way merge.
            // Never hold the storage lock across a network wait.
            if let Reconcile::Conflicts(fields) =
                store.import_workspace(&local, &merged, local_owner)?
            {
                return Ok(Some(Conflicts {
                    common: local.clone(),
                    local: store.export_workspace(self.common.id())?,
                    incoming: merged.into_owned(),
                    fields,
                }));
            }
        }
        exchange_digest(tx, rx, digest).await?;
        if merged.as_ref() != self.common.as_ref() {
            self.common = Arc::new(merged.into_owned());
            self.digest = digest;
            self.confirmed.send_replace(self.common.clone());
        }
        Ok(None)
    }
}

async fn read_ready(rx: &mut RecvStream) -> Result<()> {
    let mut ready = [0];
    rx.read_exact(&mut ready).await.map_err(disconnected)?;
    if ready != [READY] {
        return Err(invalid("unexpected workspace sync message"));
    }
    Ok(())
}

async fn exchange_digest(
    tx: &mut SendStream,
    rx: &mut RecvStream,
    digest: blake3::Hash,
) -> Result<()> {
    tx.write_all(digest.as_bytes())
        .await
        .map_err(disconnected)?;
    let mut remote = [0; 32];
    rx.read_exact(&mut remote).await.map_err(disconnected)?;
    if &remote != digest.as_bytes() {
        return Err(invalid("workspace sync baselines differ"));
    }
    Ok(())
}

async fn deadline<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(DEADLINE, future)
        .await
        .map_err(|_| disconnected("workspace sync deadline"))?
}

fn disconnected(error: impl std::fmt::Display) -> Error {
    Error::Disconnected(error.to_string())
}

#[cfg(test)]
mod tests;
