//! One read-only Docs record per host and recipient. Transfer it in the authenticated
//! device RPC, not on a public Docs, Gossip or hash-addressed Blobs listener.
mod cache;
mod watch;
pub(super) use watch::{Wait, Wake};

use super::{Grant, now, rpc, runtime::Runtime};
use crate::{EndpointAddr, EndpointId, Error, Result, SessionId};
use iroh::{Endpoint, SecretKey};
use iroh_blobs::Hash;
use iroh_docs::{Author, NamespaceSecret, Record, SignedEntry};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio_util::sync::CancellationToken;

const KEY: &[u8] = b"terminal-engine/directory/v1/";
const MAX_BYTES: usize = 64 * 1024;
const MINUTE: u64 = 60;

/// Session IDs visible to this application, not permission to open a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryEntry {
    pub host: EndpointId,
    pub sessions: Vec<SessionId>,
    /// Exclusive Unix timestamp, bounded by both device and app grants.
    pub expires: u64,
}

impl DirectoryEntry {
    pub(super) fn restrict(&mut self, grant: &Grant) {
        if let Some(session) = grant.session {
            self.sessions.retain(|id| *id == session);
        }
        if let Some(end) = grant.expires {
            self.expires = self.expires.min(end);
        }
    }

    fn content(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self).map_err(invalid)?;
        if bytes.len() > MAX_BYTES {
            return Err(Error::Invalid("directory record exceeds 64 KiB".into()));
        }
        Ok(bytes)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Query {
    known: Option<Hash>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Reply {
    Unchanged,
    Changed(Catalog),
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Catalog {
    signed: SignedEntry,
    entry: DirectoryEntry,
}

fn invalid(error: impl std::fmt::Display) -> Error {
    Error::Invalid(format!("directory: {error}"))
}

fn record_key(recipient: EndpointId) -> Vec<u8> {
    [KEY, recipient.as_bytes()].concat()
}

impl Catalog {
    fn sign(
        secret: &SecretKey,
        recipient: EndpointId,
        entry: DirectoryEntry,
        record: Record,
    ) -> Self {
        // The device is the author. Derive a separate key for the directory namespace.
        let namespace = NamespaceSecret::from_bytes(&blake3::derive_key(
            "terminal-engine directory namespace v1",
            &secret.to_bytes(),
        ));
        let signed = SignedEntry::from_parts(
            &namespace,
            &Author::from(secret.clone()),
            record_key(recipient),
            record,
        );
        Self { signed, entry }
    }

    fn verify(&self, host: EndpointId, recipient: EndpointId) -> Result<()> {
        let record = self.signed.entry();
        // Check the untrusted identifier length before using Docs' fixed-size accessors.
        if record.id().as_ref().len() != 64 + KEY.len() + 32
            || record.author().as_bytes() != host.as_bytes()
            || record.key() != record_key(recipient)
            || self.entry.host != host
            || record.timestamp() / 1_000_000 >= self.entry.expires
        {
            return Err(Error::Denied);
        }
        self.signed.verify(&()).map_err(invalid)?;
        let bytes = self.entry.content()?;
        if self.signed.content_len() != bytes.len() as u64
            || self.signed.content_hash().as_bytes() != Hash::new(bytes).as_bytes()
            || self.entry.expires > now() + 2 * MINUTE
        {
            return Err(Error::Denied);
        }
        Ok(())
    }
}

impl Runtime {
    async fn directory_entry(&self, recipient: EndpointId) -> Result<(DirectoryEntry, Grant)> {
        self.directory.as_ref().ok_or(Error::Denied)?;
        // Reject unknown identities before asking the PTY owner for anything.
        self.registry.directory_grant(recipient)?;
        let sessions = self.server.sessions().await?;
        let grant = self.registry.directory_grant(recipient)?;
        let mut entry = DirectoryEntry {
            host: self.endpoint.id(),
            sessions,
            // Stable within one minute, so a second app usually needs only an ACK.
            expires: (now() / MINUTE + 2) * MINUTE,
        };
        entry.restrict(&grant);
        entry.sessions.sort_unstable();
        if let Some(end) = self.server.publication_expiry(&entry.sessions) {
            entry.expires = entry.expires.min(end);
        }
        Ok((entry, grant))
    }

    pub(super) async fn directory_reply(
        &self,
        recipient: EndpointId,
        query: Query,
    ) -> Result<Reply> {
        let (entry, _) = self.directory_entry(recipient).await?;
        let content = entry.content()?;
        let hash = Hash::new(&content);
        if query.known == Some(hash) {
            return Ok(Reply::Unchanged);
        }
        // Docs 0.101 uses Blobs 0.103; keep its hash type at the signed-record boundary.
        let record = Record::new_current((*hash.as_bytes()).into(), content.len() as u64);
        Ok(Reply::Changed(Catalog::sign(
            self.endpoint.secret_key(),
            recipient,
            entry,
            record,
        )))
    }
}

pub(super) struct Directory {
    cache: cache::Cache,
    recipient: EndpointId,
}

impl Directory {
    pub async fn open(path: &Path, recipient: EndpointId) -> Result<Self> {
        Ok(Self {
            cache: cache::Cache::open(path).await?,
            recipient,
        })
    }

    pub async fn forget(&self, host: EndpointId) -> Result<()> {
        self.cache.replace(host, None, None).await
    }

    pub async fn read(
        &self,
        endpoint: &Endpoint,
        addr: EndpointAddr,
        cached: bool,
        forgotten: CancellationToken,
    ) -> Result<DirectoryEntry> {
        let host = addr.id;
        let existing = self.cache.load(host).await?;
        if let Some(previous) = &existing {
            previous.verify(host, self.recipient)?;
        }
        let fresh = existing
            .as_ref()
            .filter(|record| record.entry.expires > now());
        let query = Query {
            known: fresh.map(|record| (*record.signed.content_hash().as_bytes()).into()),
        };
        let result = if cached {
            Reply::Unchanged
        } else {
            match rpc::directory(endpoint, addr, query).await? {
                Some(reply) => reply,
                None => {
                    self.cache.replace(host, None, Some(forgotten)).await?;
                    return Err(Error::Denied);
                }
            }
        };
        let entry = match result {
            Reply::Unchanged => existing.ok_or(Error::Denied)?.entry,
            Reply::Changed(record) => {
                record.verify(host, self.recipient)?;
                if record.entry.expires <= now()
                    || existing.is_some_and(|old| {
                        record.signed.entry().timestamp() <= old.signed.entry().timestamp()
                            && record.signed != old.signed
                    })
                {
                    return Err(Error::Denied);
                }
                let encoded = serde_json::to_vec(&record).map_err(invalid)?;
                self.cache
                    .replace(host, Some(encoded), Some(forgotten))
                    .await?;
                record.entry
            }
        };
        if entry.expires <= now() {
            return Err(Error::Denied);
        }
        Ok(entry)
    }
}

#[cfg(test)]
mod tests;
