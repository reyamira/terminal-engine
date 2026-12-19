use std::{collections::BTreeSet, io, time::Duration};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use iroh::{
    Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey, TransportAddr, Watcher,
    endpoint::{
        BeforeConnectOutcome, ConnectOptions, Connection, EndpointHooks, Incoming, NetReportConfig,
        PortmapperConfig, QuicTransportConfig, RecvStream, SendStream, presets,
    },
};
use serde::{Serialize, de::DeserializeOwned};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

use crate::{Error, MAX_FRAME, Result};

/// Checkpoint continuations include versioned shell state in protocol 2.
/// Reject incompatible readers during negotiation, before opening a writer lease.
pub const ALPN: &[u8] = b"terminal-engine/remote/2";
/// Optional application negotiation, with the unchanged version-2 ALPN as fallback.
pub const NEGOTIATION_ALPN: &[u8] = b"terminal-engine/remote/2/capabilities/1";
// Server preference is significant: legacy-first disables optional operations
// even when both ends support negotiation.
pub(crate) const TERMINAL_PROTOCOLS: [&[u8]; 2] = [NEGOTIATION_ALPN, ALPN];

// Authenticated application close codes. Existing peers still see a normal QUIC
// application close; new clients distinguish permanent rejection from an outage.
pub(crate) const DENIED_CLOSE: u32 = 2;
pub(crate) const INVALID_CLOSE: u32 = 3;

pub(crate) fn is_terminal_alpn(alpn: &[u8]) -> bool {
    TERMINAL_PROTOCOLS.contains(&alpn)
}

const REQUEST_FRAME: usize = 128 * 1024;
const BIND_DEADLINE: Duration = Duration::from_secs(3);
#[cfg(test)]
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
const FAILOVER_HEARTBEAT: Duration = Duration::from_secs(2);
const FAST_FAILOVER_HEARTBEAT: Duration = Duration::from_millis(500);

// A lost close packet must not leave a stale writer until the QUIC idle timeout.
// This proof identifies one exact predecessor, never another tab on the same device.
pub(crate) type Binding = [u8; 32];

pub(crate) fn binding(conn: &Connection) -> Result<Binding> {
    let mut proof = [0; 32];
    conn.export_keying_material(&mut proof, b"EXPORTER-terminal-engine-replace-v1", b"")
        .map_err(|_| Error::Invalid("connection binding unavailable".into()))?;
    Ok(proof)
}

// Keep envelopes unambiguous; additive negotiation fields belong inside `negotiate`.
#[derive(Serialize, serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Opening {
    Negotiate {
        negotiate: crate::protocol::Negotiation,
    },
    Replace {
        predecessor: Binding,
    },
    Command(crate::Request),
}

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
        Self::finish_bind(self.builder(&TERMINAL_PROTOCOLS, false)).await
    }

    /// Bind one dedicated application protocol with the same private network policy.
    /// No terminal protocols, public relays, or address lookup are enabled implicitly.
    pub async fn bind_protocol(self, alpn: &'static [u8]) -> Result<Endpoint> {
        if alpn.is_empty() || alpn.len() > 255 {
            return Err(Error::Invalid("ALPN must contain 1 to 255 bytes".into()));
        }
        Self::finish_bind(self.builder(&[alpn], false)).await
    }

    /// Bind terminal traffic with faster direct-to-relay failover.
    ///
    /// With configured relays, paths use 500 ms keepalives and direct paths use
    /// a 1.5 s idle timeout. This increases idle traffic and sensitivity to loss.
    /// Direct-only endpoints retain their default transport settings.
    /// Retain and close this endpoint when shared clients and servers stop.
    pub async fn bind_with_fast_failover(self) -> Result<Endpoint> {
        let relay_enabled = !self.relays.is_empty();
        let mut builder = self.builder(&TERMINAL_PROTOCOLS, false);
        if relay_enabled {
            builder = builder.transport_config(failover_transport(FAST_FAILOVER_HEARTBEAT));
        }
        Self::finish_bind(builder).await
    }

    /// Bind a dedicated, explicitly enabled task-execution endpoint.
    /// Terminal and device protocols are not advertised on this endpoint.
    pub async fn bind_execution(self) -> Result<Endpoint> {
        Self::finish_bind(self.builder(&[crate::execution::ALPN], false)).await
    }

    /// Bind a dedicated endpoint for explicit workspace metadata exchanges.
    pub async fn bind_workspace(self) -> Result<Endpoint> {
        Self::finish_bind(self.builder(
            &[
                crate::workspace::exchange::ALPN,
                crate::workspace::sync::ALPN,
            ],
            false,
        ))
        .await
    }

    /// Enable private device lookup and the pairing protocol explicitly.
    #[cfg(feature = "device")]
    pub async fn bind_device(
        self,
        config: &crate::device::discovery::Discovery,
    ) -> Result<Endpoint> {
        let id = self.secret.public();
        let builder = self.builder(&[NEGOTIATION_ALPN, ALPN, crate::device::PAIR_ALPN], true);
        let builder = config.configure(builder, id).await?;
        Self::finish_bind(builder).await
    }

    fn builder(self, alpns: &[&'static [u8]], allow_lookup: bool) -> iroh::endpoint::Builder {
        let policy = RelayPolicy {
            relays: self.relays.iter().cloned().collect(),
            alpns: alpns.to_vec(),
            allow_lookup,
        };
        let mut builder = Endpoint::builder(presets::Minimal);
        let relay_mode = if self.relays.is_empty() {
            RelayMode::Disabled
        } else {
            // Leave time for QUIC to retransmit on a relay within the client's
            // 10 s request deadline. Keep Iroh's three-heartbeat margin and its
            // separate relay idle timeout. Direct-only peers need no extra pings.
            builder = builder.transport_config(failover_transport(FAILOVER_HEARTBEAT));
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
        builder
            .secret_key(self.secret)
            .alpns(alpns.iter().map(|alpn| alpn.to_vec()).collect())
            .relay_mode(relay_mode)
            .clear_address_lookup()
            .dns_resolver(dns)
            .portmapper_config(PortmapperConfig::Disabled)
            .net_report_config(reports)
            .hooks(policy)
    }

    async fn finish_bind(builder: iroh::endpoint::Builder) -> Result<Endpoint> {
        let endpoint = builder.bind().await.map_err(disconnected)?;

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

fn failover_transport(heartbeat: Duration) -> QuicTransportConfig {
    QuicTransportConfig::builder()
        .default_path_keep_alive_interval(heartbeat)
        .default_path_max_idle_timeout(3 * heartbeat)
        .build()
}

#[derive(Debug)]
struct RelayPolicy {
    relays: BTreeSet<RelayUrl>,
    alpns: Vec<&'static [u8]>,
    allow_lookup: bool,
}

impl EndpointHooks for RelayPolicy {
    async fn before_connect<'a>(
        &'a self,
        addr: &'a EndpointAddr,
        alpn: &'a [u8],
    ) -> BeforeConnectOutcome {
        let permitted = (!addr.is_empty() || self.allow_lookup)
            && self.alpns.contains(&alpn)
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

#[cfg(test)]
pub(crate) async fn dial(endpoint: &Endpoint, addr: EndpointAddr) -> Result<Connection> {
    dial_with_timeout(endpoint, addr, HANDSHAKE_DEADLINE).await
}

pub(crate) async fn dial_with_timeout(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    handshake_timeout: Duration,
) -> Result<Connection> {
    dial_on(endpoint, addr, false, handshake_timeout).await
}

#[cfg(feature = "device")]
pub(crate) async fn dial_device_with_timeout(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    handshake_timeout: Duration,
) -> Result<Connection> {
    dial_on(endpoint, addr, true, handshake_timeout).await
}

async fn dial_on(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    device: bool,
    handshake_timeout: Duration,
) -> Result<Connection> {
    if addr.is_empty() && !device {
        return Err(Error::Invalid(
            "an explicit direct address or relay is required".into(),
        ));
    }
    let options = ConnectOptions::new().with_additional_alpns(vec![ALPN.to_vec()]);
    tokio::time::timeout(handshake_timeout, async {
        let connecting = endpoint
            .connect_with_opts(addr, NEGOTIATION_ALPN, options)
            .await
            .map_err(disconnected)?;
        connecting.await.map_err(connecting_error)
    })
    .await
    .map_err(|_| Error::Disconnected("connection handshake timed out".into()))?
}

#[cfg(test)]
pub(crate) async fn accept(incoming: Incoming) -> Result<Connection> {
    accept_with_timeout(incoming, HANDSHAKE_DEADLINE).await
}

pub(crate) async fn accept_with_timeout(
    incoming: Incoming,
    handshake_timeout: Duration,
) -> Result<Connection> {
    // Await the full authenticated handshake; never accept 0-RTT requests.
    let connection = tokio::time::timeout(handshake_timeout, incoming)
        .await
        .map_err(|_| Error::Disconnected("connection handshake timed out".into()))?
        .map_err(disconnected)?;
    if !is_terminal_alpn(connection.alpn()) {
        connection.close(1u32.into(), b"unsupported protocol");
        return Err(Error::Invalid("unsupported remote protocol".into()));
    }
    Ok(connection)
}

/// Complete an authenticated handshake before dispatching the device ALPN.
#[cfg(feature = "device")]
pub(crate) async fn accept_device_with_timeout(
    incoming: Incoming,
    handshake_timeout: Duration,
) -> Result<Connection> {
    let connection = tokio::time::timeout(handshake_timeout, incoming)
        .await
        .map_err(|_| Error::Disconnected("connection handshake timed out".into()))?
        .map_err(disconnected)?;
    if !is_terminal_alpn(connection.alpn()) && connection.alpn() != crate::device::PAIR_ALPN {
        connection.close(1u32.into(), b"unsupported protocol");
        return Err(Error::Invalid("unsupported device protocol".into()));
    }
    Ok(connection)
}

pub(crate) struct Wire {
    send: FramedWrite<SendStream, LengthDelimitedCodec>,
    receive: FramedRead<RecvStream, LengthDelimitedCodec>,
    reset_on_drop: bool,
}

impl Wire {
    fn new(send: SendStream, receive: RecvStream, client: bool, receive_limit: usize) -> Self {
        Self {
            send: FramedWrite::new(send, codec(MAX_FRAME)),
            receive: FramedRead::new(receive, codec(receive_limit)),
            reset_on_drop: client,
        }
    }

    /// Observe peer cancellation without treating a request half-close as cancellation.
    pub(crate) async fn cancelled(&self) {
        let _ = self.send.get_ref().stopped().await;
    }

    #[cfg(feature = "blobs")]
    pub(crate) fn blob_streams(&mut self) -> Result<(&mut SendStream, &mut RecvStream)> {
        // Both sides wait for the framed acknowledgement before switching.
        // Reject pipelined bytes rather than losing the codec's buffered input.
        if !self.receive.read_buffer().is_empty() || !self.send.write_buffer().is_empty() {
            return Err(Error::Invalid("unexpected buffered blob data".into()));
        }
        self.reset_on_drop = true;
        Ok((self.send.get_mut(), self.receive.get_mut()))
    }

    #[cfg(feature = "blobs")]
    pub(crate) fn blob_finished(&mut self) {
        self.reset_on_drop = false;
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
    Ok(Wire::new(send, receive, true, MAX_FRAME))
}

pub(crate) async fn accept_stream(connection: &Connection) -> Result<Wire> {
    accept_stream_with_limit(connection, REQUEST_FRAME).await
}

pub(crate) async fn accept_stream_with_limit(
    connection: &Connection,
    request_limit: usize,
) -> Result<Wire> {
    // QUIC only announces the stream after the peer sends data on it.
    let (send, receive) = connection.accept_bi().await.map_err(disconnected)?;
    Ok(Wire::new(send, receive, false, request_limit))
}

pub(crate) async fn send<T: Serialize>(wire: &mut Wire, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|error| Error::Invalid(error.to_string()))?;
    if bytes.len() > MAX_FRAME {
        return Err(Error::Invalid("remote frame exceeds the size limit".into()));
    }
    wire.send.send(Bytes::from(bytes)).await.map_err(wire_error)
}

/// Binary resource frames share framing, but never JSON or the ordered command stream.
pub(crate) async fn send_bytes(wire: &mut Wire, bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_FRAME {
        return Err(Error::Invalid("binary frame exceeds the size limit".into()));
    }
    wire.send
        .send(Bytes::copy_from_slice(bytes))
        .await
        .map_err(wire_error)
}

pub(crate) async fn receive_bytes(wire: &mut Wire) -> Result<Vec<u8>> {
    wire.receive
        .next()
        .await
        .ok_or_else(|| Error::Disconnected("binary stream closed".into()))?
        .map(|bytes| bytes.to_vec())
        .map_err(wire_error)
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

fn rejection(error: &iroh::endpoint::ConnectionError) -> Option<Error> {
    match error {
        iroh::endpoint::ConnectionError::ApplicationClosed(close)
            if close.error_code == DENIED_CLOSE.into() =>
        {
            Some(Error::Denied)
        }
        iroh::endpoint::ConnectionError::ApplicationClosed(close)
            if close.error_code == INVALID_CLOSE.into() =>
        {
            Some(Error::Invalid("peer rejected the remote protocol".into()))
        }
        _ => None,
    }
}

fn connecting_error(error: impl std::error::Error + 'static) -> Error {
    let mut source: &dyn std::error::Error = &error;
    loop {
        if let Some(error) = source.downcast_ref::<iroh::endpoint::ConnectionError>()
            && let Some(rejection) = rejection(error)
        {
            return rejection;
        }
        match source.source() {
            Some(next) => source = next,
            None => return disconnected(error),
        }
    }
}

pub(crate) fn connection_error(connection: &Connection, error: Error) -> Error {
    if matches!(error, Error::Disconnected(_) | Error::Io(_))
        && let Some(reason) = connection.close_reason()
        && let Some(rejection) = rejection(&reason)
    {
        return rejection;
    }
    error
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

#[cfg(test)]
mod negotiation_tests;

#[cfg(test)]
mod compat_tests;

#[cfg(test)]
mod semantic_tests;

#[cfg(test)]
mod collaboration_tests;
