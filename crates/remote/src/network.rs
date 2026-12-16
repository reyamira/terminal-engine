use std::{collections::BTreeSet, io, time::Duration};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use iroh::{
    Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey, TransportAddr, Watcher,
    endpoint::{
        BeforeConnectOutcome, Connection, EndpointHooks, Incoming, NetReportConfig,
        PortmapperConfig, RecvStream, SendStream, presets,
    },
};
use serde::{Serialize, de::DeserializeOwned};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

use crate::{Error, MAX_FRAME, Result};

const ALPN: &[u8] = b"terminal-engine/remote/1";
const REQUEST_FRAME: usize = 128 * 1024;
const BIND_DEADLINE: Duration = Duration::from_secs(3);
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);

/// Endpoint identity and explicitly selected, self-hosted relay servers.
///
/// An empty relay list enables direct connections only. No address publication,
/// endpoint lookup, public DNS fallback, or environment proxy is enabled. Relay
/// hostnames use the system DNS configuration. The caller must trust configured
/// relays and authorized peers: Iroh can learn additional routes from a peer.
#[derive(Clone)]
pub struct Network {
    pub secret: SecretKey,
    pub relays: Vec<RelayUrl>,
}

impl Network {
    pub fn direct(secret: SecretKey) -> Self {
        Self {
            secret,
            relays: Vec::new(),
        }
    }

    pub async fn bind(self) -> Result<Endpoint> {
        let policy = RelayPolicy {
            relays: self.relays.iter().cloned().collect(),
        };
        let relay_mode = if self.relays.is_empty() {
            RelayMode::Disabled
        } else {
            RelayMode::custom(self.relays)
        };
        let mut reports = NetReportConfig::minimal();
        // Probe only the configured relays. This also supports HTTP-only relays
        // and networks where QUIC address discovery is blocked.
        reports.https_probes = !policy.relays.is_empty();
        let dns = iroh::dns::DnsResolver::builder()
            .with_system_defaults()
            .disable_fallback()
            .build();
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(self.secret)
            .alpns(vec![ALPN.to_vec()])
            .relay_mode(relay_mode)
            .clear_address_lookup()
            .dns_resolver(dns)
            .portmapper_config(PortmapperConfig::Disabled)
            .net_report_config(reports)
            .hooks(policy)
            .bind()
            .await
            .map_err(disconnected)?;

        // Do not await online(): it waits forever in direct mode or when all
        // configured relays are unavailable. Wait only for local bind results.
        let mut addresses = endpoint.watch_addr();
        let ready = tokio::time::timeout(BIND_DEADLINE, async {
            loop {
                if addresses
                    .get()
                    .ip_addrs()
                    .any(|addr| !addr.ip().is_unspecified() && addr.port() != 0)
                {
                    return Ok(());
                }
                addresses.updated().await.map_err(disconnected)?;
            }
        })
        .await
        .map_err(|_| Error::Disconnected("local address discovery timed out".into()))
        .and_then(|result| result);
        if let Err(error) = ready {
            endpoint.close().await;
            return Err(error);
        }
        Ok(endpoint)
    }
}

#[derive(Debug)]
struct RelayPolicy {
    relays: BTreeSet<RelayUrl>,
}

impl EndpointHooks for RelayPolicy {
    async fn before_connect<'a>(
        &'a self,
        addr: &'a EndpointAddr,
        alpn: &'a [u8],
    ) -> BeforeConnectOutcome {
        let permitted = !addr.is_empty()
            && alpn == ALPN
            && addr.addrs.iter().all(|addr| match addr {
                TransportAddr::Ip(_) => true,
                TransportAddr::Relay(url) => self.relays.contains(url),
                _ => false,
            });
        if permitted {
            BeforeConnectOutcome::Accept
        } else {
            BeforeConnectOutcome::Reject
        }
    }
}

pub(crate) async fn dial(endpoint: &Endpoint, addr: EndpointAddr) -> Result<Connection> {
    if addr.is_empty() {
        return Err(Error::Invalid(
            "an explicit direct address or relay is required".into(),
        ));
    }
    tokio::time::timeout(HANDSHAKE_DEADLINE, endpoint.connect(addr, ALPN))
        .await
        .map_err(|_| Error::Disconnected("connection handshake timed out".into()))?
        .map_err(disconnected)
}

pub(crate) async fn accept(incoming: Incoming) -> Result<Connection> {
    // Await the full authenticated handshake; never accept 0-RTT requests.
    let connection = tokio::time::timeout(HANDSHAKE_DEADLINE, incoming)
        .await
        .map_err(|_| Error::Disconnected("connection handshake timed out".into()))?
        .map_err(disconnected)?;
    if connection.alpn() != ALPN {
        connection.close(1u32.into(), b"unsupported protocol");
        return Err(Error::Invalid("unsupported remote protocol".into()));
    }
    Ok(connection)
}

pub(crate) struct Wire {
    send: FramedWrite<SendStream, LengthDelimitedCodec>,
    receive: FramedRead<RecvStream, LengthDelimitedCodec>,
    reset_on_drop: bool,
}

impl Wire {
    fn new(send: SendStream, receive: RecvStream, client: bool) -> Self {
        Self {
            send: FramedWrite::new(send, codec(MAX_FRAME)),
            receive: FramedRead::new(
                receive,
                codec(if client { MAX_FRAME } else { REQUEST_FRAME }),
            ),
            reset_on_drop: client,
        }
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        if self.reset_on_drop {
            // Client cancellation must abort server work, including a pending
            // Watch. Finishing the request direction would not distinguish
            // cancellation from an intentional half-close.
            let _ = self.send.get_mut().reset(0u32.into());
            let _ = self.receive.get_mut().stop(0u32.into());
        }
        // Server SendStream drop gracefully finishes all queued response data.
        // RecvStream drop stops the unused request direction.
    }
}

fn codec(limit: usize) -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .max_frame_length(limit)
        .new_codec()
}

pub(crate) async fn open(connection: &Connection) -> Result<Wire> {
    let (send, receive) = connection.open_bi().await.map_err(disconnected)?;
    Ok(Wire::new(send, receive, true))
}

pub(crate) async fn accept_stream(connection: &Connection) -> Result<Wire> {
    // QUIC only announces the stream after the peer sends data on it.
    let (send, receive) = connection.accept_bi().await.map_err(disconnected)?;
    Ok(Wire::new(send, receive, false))
}

pub(crate) async fn send<T: Serialize>(wire: &mut Wire, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|error| Error::Invalid(error.to_string()))?;
    if bytes.len() > MAX_FRAME {
        return Err(Error::Invalid("remote frame exceeds the size limit".into()));
    }
    wire.send.send(Bytes::from(bytes)).await.map_err(wire_error)
}

pub(crate) async fn receive<T: DeserializeOwned>(wire: &mut Wire) -> Result<T> {
    let bytes = wire
        .receive
        .next()
        .await
        .ok_or_else(|| Error::Disconnected("remote stream closed".into()))?
        .map_err(wire_error)?;
    serde_json::from_slice(&bytes).map_err(|error| Error::Invalid(error.to_string()))
}

fn disconnected(error: impl std::fmt::Display) -> Error {
    Error::Disconnected(error.to_string())
}

fn wire_error(error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => {
            Error::Invalid(error.to_string())
        }
        _ => disconnected(error),
    }
}

#[cfg(test)]
mod tests;
