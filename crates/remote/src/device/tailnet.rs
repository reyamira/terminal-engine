//! Explicit, read-only Tailscale or Headscale LocalAPI integration.
//!
//! No default socket, daemon probing, login, or policy mutation is performed.
//! The configured Unix socket is a trusted local authority. Application grants
//! must bind an engine key to the node observed on the selected QUIC IP path.

use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, client::conn::http1};
use hyper_util::rt::TokioIo;
use iroh::{TransportAddr, endpoint::Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Grant, now};
use crate::{Access, EndpointId, Error, Result, SessionId};

const MAX_RESPONSE: usize = 1024 * 1024;
const MAX_CAPABILITIES: usize = 32;
const DEADLINE: Duration = Duration::from_secs(3);
const MAX_TTL: u64 = 300;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tailnet {
    pub enabled: bool,
    /// Explicit local Unix socket path. Empty by default.
    pub socket: PathBuf,
    /// A custom application capability, not a node tag or a built-in capability.
    pub capability: String,
    pub max_access: Access,
    pub max_session: Option<SessionId>,
    pub max_ttl_secs: u64,
}

impl Default for Tailnet {
    fn default() -> Self {
        Self {
            enabled: false,
            socket: PathBuf::new(),
            capability: "https://terminal-engine.dev/cap/device".into(),
            max_access: Access::READ_ONLY,
            max_session: None,
            max_ttl_secs: 60,
        }
    }
}

impl Tailnet {
    fn validate(&self) -> Result<()> {
        if !self.enabled {
            return Err(Error::Denied);
        }
        if !self.socket.is_absolute()
            || !self.capability.starts_with("https://")
            || self.capability.len() > 256
            || !(1..=MAX_TTL).contains(&self.max_ttl_secs)
        {
            return Err(Error::Invalid("invalid tailnet configuration".into()));
        }
        Ok(())
    }

    /// Returns the daemon's status, including its discovered peers. This does
    /// not advertise endpoints or trust peer-supplied endpoint addresses.
    pub async fn peers(&self) -> Result<Value> {
        self.get("/localapi/v0/status?peers=true").await
    }

    /// Imports one short-lived grant from the trusted local daemon. Relayed,
    /// public-IP, subnet-routed, ambiguous, expired, and unbound peers fail closed.
    pub async fn authorize(&self, conn: &Connection) -> Result<Grant> {
        self.validate()?;
        let observed = selected_peer(conn)?;
        let grant = self.authorize_peer(observed, conn.remote_id()).await?;
        // Do not authorize a connection that migrated while LocalAPI answered.
        if conn.close_reason().is_some() || selected_peer(conn)? != observed {
            return Err(Error::Denied);
        }
        Ok(grant)
    }

    async fn authorize_peer(&self, observed: SocketAddr, endpoint: EndpointId) -> Result<Grant> {
        if !is_tailnet(observed.ip()) {
            return Err(Error::Denied);
        }
        let addr = observed.to_string().replace('[', "%5B").replace(']', "%5D");
        let value = self
            .get(&format!("/localapi/v0/whois?addr={addr}&proto=udp"))
            .await?;
        self.import(value, observed.ip(), endpoint, now())
    }

    fn import(
        &self,
        value: Value,
        observed: IpAddr,
        endpoint: EndpointId,
        time: u64,
    ) -> Result<Grant> {
        self.validate()?;
        let mut who: WhoIs = serde_json::from_value(value).map_err(|_| Error::Denied)?;
        if !is_tailnet(observed)
            || !who.node.machine_authorized
            || who.node.expired
            || who.node.id == 0
            || who.node.stable_id.is_empty()
            || who.node.addresses.len() > 32
            || !who
                .node
                .addresses
                .iter()
                .any(|address| exact_host(address, observed))
        {
            return Err(Error::Denied);
        }
        let node_expiry = match who.node.key_expiry.as_deref() {
            None | Some("0001-01-01T00:00:00Z") => u64::MAX,
            Some(value) => {
                let expiry = time::OffsetDateTime::parse(
                    value,
                    &time::format_description::well_known::Rfc3339,
                )
                .map_err(|_| Error::Denied)?
                .unix_timestamp();
                let expiry = u64::try_from(expiry).map_err(|_| Error::Denied)?;
                if expiry <= time {
                    return Err(Error::Denied);
                }
                expiry
            }
        };
        let entries = who.cap_map.remove(&self.capability).ok_or(Error::Denied)?;
        if entries.len() > MAX_CAPABILITIES {
            return Err(Error::Denied);
        }
        let mut matching = None;
        for entry in entries {
            // Reject malformed application policy instead of guessing its meaning.
            let binding: Binding = serde_json::from_value(entry).map_err(|_| Error::Denied)?;
            if binding.endpoint != endpoint {
                continue;
            }
            if matching.is_some() {
                return Err(Error::Denied);
            }
            let mut grant = binding.grant;
            let expires = grant.expires.ok_or(Error::Denied)?;
            if expires <= time
                || (grant.access.write && !self.max_access.write)
                || (grant.access.history && !self.max_access.history)
                || (grant.access.files && !self.max_access.files)
                || (grant.session.is_some() && grant.access.files)
                || self
                    .max_session
                    .is_some_and(|session| grant.session != Some(session))
            {
                return Err(Error::Denied);
            }
            grant.expires = Some(
                expires
                    .min(node_expiry)
                    .min(time.saturating_add(self.max_ttl_secs)),
            );
            matching = Some(grant);
        }
        matching.ok_or(Error::Denied)
    }

    #[cfg(unix)]
    async fn get(&self, path: &str) -> Result<Value> {
        self.validate()?;
        let operation = async {
            let socket = tokio::net::UnixStream::connect(&self.socket).await?;
            let (mut sender, connection) = http1::Builder::new()
                .max_headers(64)
                .max_buf_size(32 * 1024)
                .handshake(TokioIo::new(socket))
                .await
                .map_err(local_error)?;
            let _driver = Driver(tokio::spawn(connection));
            let request = Request::builder()
                .uri(path)
                .header("Host", "local-tailscaled.sock")
                .header("Accept", "application/json")
                .body(Empty::<Bytes>::new())
                .map_err(local_error)?;
            let response = sender.send_request(request).await.map_err(local_error)?;
            if response.status() != hyper::StatusCode::OK {
                return Err(Error::Denied);
            }
            let body = Limited::new(response.into_body(), MAX_RESPONSE)
                .collect()
                .await
                .map_err(local_error)?
                .to_bytes();
            serde_json::from_slice(&body).map_err(local_error)
        };
        tokio::time::timeout(DEADLINE, operation)
            .await
            .map_err(|_| Error::Remote("tailnet LocalAPI deadline exceeded".into()))?
    }

    #[cfg(not(unix))]
    async fn get(&self, _path: &str) -> Result<Value> {
        self.validate()?;
        Err(Error::Invalid(
            "tailnet LocalAPI requires a Unix socket".into(),
        ))
    }
}

#[cfg(unix)]
struct Driver(tokio::task::JoinHandle<std::result::Result<(), hyper::Error>>);

#[cfg(unix)]
impl Drop for Driver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn local_error(error: impl std::fmt::Display) -> Error {
    Error::Remote(format!("tailnet LocalAPI: {error}"))
}

fn selected_peer(conn: &Connection) -> Result<SocketAddr> {
    let paths = conn.paths();
    let path = paths
        .iter()
        .find(|path| path.is_selected())
        .ok_or(Error::Denied)?;
    match path.remote_addr() {
        TransportAddr::Ip(addr) if is_tailnet(addr.ip()) => Ok(*addr),
        _ => Err(Error::Denied),
    }
}

/// Recognize a tailnet address range, not proof of identity or authorization.
pub fn is_tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            octets[0] == 100 && octets[1] & 0xc0 == 0x40
        }
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

fn exact_host(prefix: &str, observed: IpAddr) -> bool {
    let Some((ip, bits)) = prefix.split_once('/') else {
        return false;
    };
    let expected = if observed.is_ipv4() { "32" } else { "128" };
    bits == expected && ip.parse::<IpAddr>().ok() == Some(observed)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WhoIs {
    node: Node,
    cap_map: BTreeMap<String, Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Node {
    #[serde(rename = "ID")]
    id: u64,
    #[serde(rename = "StableID")]
    stable_id: String,
    addresses: Vec<String>,
    machine_authorized: bool,
    #[serde(default)]
    expired: bool,
    #[serde(default)]
    key_expiry: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    endpoint: EndpointId,
    grant: Grant,
}

#[cfg(test)]
mod tests;
