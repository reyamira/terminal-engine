//! One opt-in workspace exchange between two explicitly selected peers.
//! No listener or catalog mutation is started by preparing an exchange.

use super::{Limits, Snapshot, invalid};
use crate::{EndpointAddr, EndpointId, Error, Result};
use iroh::{
    Endpoint,
    endpoint::{Connection, Incoming},
};
use std::time::Duration;

pub const ALPN: &[u8] = b"terminal-engine/workspace/1";
const DEADLINE: Duration = Duration::from_secs(15);

/// Both peers must select the same workspace and common ancestor. Prepare a new
/// exchange after editing the workspace. Successful transport does not commit it.
pub struct Exchange {
    peer: EndpointId,
    ancestor: blake3::Hash,
    snapshot: Vec<u8>,
    id: super::WorkspaceId,
    limits: Limits,
}

impl Exchange {
    /// Only authorize peers allowed to see all metadata and membership in this workspace.
    pub fn new(
        peer: EndpointId,
        common: &Snapshot,
        current: &Snapshot,
        limits: Limits,
    ) -> Result<Self> {
        if common.id() != current.id() {
            return Err(invalid("cannot exchange unrelated workspaces"));
        }
        let ancestor = blake3::hash(&common.to_bytes(limits)?);
        Ok(Self {
            peer,
            ancestor,
            snapshot: current.to_bytes(limits)?,
            id: current.id(),
            limits,
        })
    }

    /// Dial the selected peer on a dedicated [`crate::Network::bind_workspace`] endpoint.
    pub async fn connect(&self, endpoint: &Endpoint, address: EndpointAddr) -> Result<Snapshot> {
        if address.id != self.peer {
            return Err(Error::Denied);
        }
        tokio::time::timeout(DEADLINE, async {
            let connection = endpoint
                .connect(address, ALPN)
                .await
                .map_err(disconnected)?;
            self.transfer(connection, true).await
        })
        .await
        .map_err(|_| disconnected("workspace exchange timed out"))?
    }

    /// Handle one incoming connection, never a 0-RTT stream. The caller owns admission.
    pub async fn accept(&self, incoming: Incoming) -> Result<Snapshot> {
        tokio::time::timeout(DEADLINE, async {
            let connection = incoming.await.map_err(disconnected)?;
            self.transfer(connection, false).await
        })
        .await
        .map_err(|_| disconnected("workspace exchange timed out"))?
    }

    async fn transfer(&self, connection: Connection, initiate: bool) -> Result<Snapshot> {
        if connection.alpn() != ALPN || connection.remote_id() != self.peer {
            connection.close(1u32.into(), b"denied");
            return Err(Error::Denied);
        }
        let (mut tx, mut rx) = if initiate {
            connection.open_bi().await.map_err(disconnected)?
        } else {
            connection.accept_bi().await.map_err(disconnected)?
        };
        // Compare only the baseline hash (including the workspace ID) first. Never
        // send a snapshot when the other side is reconciling a different baseline.
        tx.write_all(self.ancestor.as_bytes())
            .await
            .map_err(disconnected)?;
        let mut digest = [0; 32];
        rx.read_exact(&mut digest).await.map_err(disconnected)?;
        if &digest != self.ancestor.as_bytes() {
            return Err(invalid("workspace baselines differ"));
        }
        // Read concurrently to avoid a flow-control deadlock between large senders.
        let limit = usize::try_from(self.limits.max_file_bytes).map_err(invalid)?;
        let send = async {
            tx.write_all(&self.snapshot).await.map_err(disconnected)?;
            tx.finish().map_err(disconnected)?;
            if tx.stopped().await.map_err(disconnected)?.is_some() {
                return Err(disconnected("workspace stream stopped"));
            }
            Ok(())
        };
        let receive = async {
            let bytes = rx.read_to_end(limit).await.map_err(disconnected)?;
            let snapshot = Snapshot::from_bytes(&bytes, self.limits)?;
            if snapshot.id() != self.id {
                return Err(invalid("unexpected workspace identity"));
            }
            Ok(snapshot)
        };
        let ((), incoming) = tokio::try_join!(send, receive)?;
        Ok(incoming)
    }
}

fn disconnected(error: impl std::fmt::Display) -> Error {
    Error::Disconnected(error.to_string())
}
