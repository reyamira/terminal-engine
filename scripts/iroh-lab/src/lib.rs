//! Private endpoints shared by the standalone protocol experiments.
use std::collections::HashSet;

use iroh::{
    Endpoint, EndpointAddr, EndpointId, SecretKey, TransportAddr,
    endpoint::{
        AfterHandshakeOutcome, BeforeConnectOutcome, Connection, EndpointHooks, NetReportConfig,
        PortmapperConfig, presets,
    },
};

#[derive(Debug)]
struct Allowed(HashSet<EndpointId>);

impl EndpointHooks for Allowed {
    async fn before_connect<'a>(
        &'a self,
        addr: &'a EndpointAddr,
        _: &'a [u8],
    ) -> BeforeConnectOutcome {
        if self.0.contains(&addr.id)
            && addr
                .addrs
                .iter()
                .all(|route| matches!(route, TransportAddr::Ip(ip) if ip.ip().is_loopback()))
        {
            BeforeConnectOutcome::Accept
        } else {
            BeforeConnectOutcome::Reject
        }
    }

    async fn after_handshake<'a>(&'a self, conn: &'a Connection) -> AfterHandshakeOutcome {
        if self.0.contains(&conn.remote_id()) {
            AfterHandshakeOutcome::Accept
        } else {
            AfterHandshakeOutcome::Reject {
                error_code: 1u32.into(),
                reason: b"unapproved lab peer".to_vec(),
            }
        }
    }
}

pub async fn endpoint(
    key: SecretKey,
    peers: impl IntoIterator<Item = EndpointId>,
) -> anyhow::Result<Endpoint> {
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")?
        .clear_address_lookup()
        .clear_relay_transports()
        .net_report_config(NetReportConfig::minimal())
        .portmapper_config(PortmapperConfig::Disabled)
        .hooks(Allowed(peers.into_iter().collect()))
        .bind()
        .await?;
    Ok(endpoint)
}

/// Use the actual bound socket even before asynchronous address discovery completes.
pub fn address(endpoint: &Endpoint) -> EndpointAddr {
    let socket = endpoint
        .bound_sockets()
        .into_iter()
        .find(|s| s.ip().is_loopback())
        .expect("lab endpoint bound on loopback");
    EndpointAddr::from(endpoint.id()).with_ip_addr(socket)
}

/// Terminal protocol only: the lab never accepts pairing or public discovery.
pub async fn terminal_endpoint(
    key: SecretKey,
    peers: impl IntoIterator<Item = EndpointId>,
) -> anyhow::Result<Endpoint> {
    let host = endpoint(key, peers).await?;
    host.set_alpns(vec![
        terminal_engine_remote::NEGOTIATION_ALPN.to_vec(),
        terminal_engine_remote::TERMINAL_ALPN.to_vec(),
    ]);
    Ok(host)
}
