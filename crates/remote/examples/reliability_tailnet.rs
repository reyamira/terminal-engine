//! Read-only, opt-in acceptance against a current trusted Tailscale/Headscale LocalAPI.
//! Never uses a device state directory, enrolls a peer, or changes daemon policy.
//! Run with --help for the two-host invocation and existing-policy requirements.

#[cfg(not(all(unix, feature = "device")))]
fn main() -> std::process::ExitCode {
    eprintln!("reliability_tailnet requires Unix and --features device");
    std::process::ExitCode::FAILURE
}

#[cfg(all(unix, feature = "device"))]
fn main() -> std::process::ExitCode {
    match live::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("FAIL live tailnet acceptance: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(all(unix, feature = "device"))]
mod live {
    use std::{
        error::Error,
        net::{IpAddr, SocketAddr},
        path::PathBuf,
        time::Duration,
    };

    use iroh::{Endpoint, endpoint::Connection};
    use terminal_engine_remote::{
        Access, EndpointAddr, EndpointId, Network, TERMINAL_ALPN, Uuid,
        device::tailnet::{Tailnet, is_tailnet},
        read_key,
    };

    type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

    #[tokio::main(flavor = "current_thread")]
    pub async fn run() -> Result<()> {
        let args = std::env::args().skip(1).collect::<Vec<_>>();
        if args.iter().any(|arg| arg == "--help" || arg == "-h") {
            println!(
                "Usage:
  reliability_tailnet status SOCKET
  reliability_tailnet listen SOCKET KEY LOCAL_TAILNET_IP EXPECTED_PEER_ID
  reliability_tailnet dial SOCKET KEY PEER_ID PEER_TAILNET_IP:PORT

Requires TERMINAL_ENGINE_LIVE_TAILNET=1 and --features device.
SOCKET is an explicit trusted absolute LocalAPI Unix socket.
Status checks local readiness without displaying peer information.
For listen/dial, use two connected nodes with UDP reachability.
KEY is an existing private engine test identity, not a Tailscale credential.
Current policy must already bind each remote engine ID to an unexpired read-only
application capability: https://terminal-engine.dev/cap/device.
Run listen first; use its printed address for dial within 30 seconds.
No login, enrollment, key generation, policy changes, or terminal access occurs.
Do not use a live application's identity: these endpoints are separate test processes."
            );
            return Ok(());
        }
        if std::env::var("TERMINAL_ENGINE_LIVE_TAILNET").as_deref() != Ok("1") {
            return Err(
                "set TERMINAL_ENGINE_LIVE_TAILNET=1 to permit this live network check".into(),
            );
        }
        let local = args.len() == 2 && args[0] == "status";
        if !local && (args.len() != 5 || !matches!(args[0].as_str(), "listen" | "dial")) {
            return Err("invalid arguments; see --help".into());
        }
        let tailnet = Tailnet {
            enabled: true,
            socket: PathBuf::from(&args[1]),
            max_access: Access::READ_ONLY,
            max_ttl_secs: 30,
            ..Default::default()
        };
        // Query only the explicitly trusted socket. Never discover a daemon or
        // fall back to a public service if that socket or its policy is absent.
        let status = tailnet.peers().await?;
        if status.get("BackendState").and_then(|v| v.as_str()) != Some("Running") {
            return Err("the trusted LocalAPI does not report a running tailnet".into());
        }
        if local {
            let assigned = status
                .pointer("/Self/TailscaleIPs")
                .and_then(|ips| ips.as_array())
                .is_some_and(|ips| {
                    ips.iter()
                        .filter_map(|ip| ip.as_str()?.parse().ok())
                        .any(is_tailnet)
                });
            if !assigned {
                return Err("no local tailnet address is assigned".into());
            }
            println!(
                "PASS live LocalAPI: running, with a local tailnet address. No peer contacted."
            );
            return Ok(());
        }
        let key = read_key(&PathBuf::from(&args[2]))?;
        let endpoint = Network::direct(key).bind().await?;
        let result = tokio::time::timeout(Duration::from_secs(30), async {
            match args[0].as_str() {
                "listen" => {
                    let ip: IpAddr = args[3].parse()?;
                    let expected: EndpointId = args[4].parse()?;
                    if !is_tailnet(ip) || !self_ip(&status, ip) {
                        return Err("listen IP must belong to this LocalAPI's tailnet node".into());
                    }
                    let address = endpoint
                        .addr()
                        .ip_addrs()
                        .find(|addr| addr.ip() == ip)
                        .map(|addr| addr.to_owned())
                        .ok_or(
                            "the endpoint did not discover the requested local tailnet address",
                        )?;
                    println!("LISTEN {} {address}", endpoint.id());
                    listen(&endpoint, &tailnet, expected).await
                }
                "dial" => {
                    let peer: EndpointId = args[3].parse()?;
                    let address: SocketAddr = args[4].parse()?;
                    if !is_tailnet(address.ip()) || address.port() == 0 || peer == endpoint.id() {
                        return Err(
                            "dial requires another node's explicit tailnet address and engine ID"
                                .into(),
                        );
                    }
                    let connection = endpoint
                        .connect(
                            EndpointAddr::from(peer).with_ip_addr(address),
                            TERMINAL_ALPN,
                        )
                        .await?;
                    let result = dial(&connection, &tailnet).await;
                    connection.close(0u32.into(), b"acceptance complete");
                    result
                }
                _ => unreachable!(),
            }
        })
        .await;
        endpoint.close().await;
        result.map_err(|_| "live acceptance exceeded its 30-second deadline")??;
        println!(
            "PASS live tailnet: current LocalAPI authorized both engine identities on direct tailnet QUIC"
        );
        Ok(())
    }

    fn self_ip(status: &serde_json::Value, ip: IpAddr) -> bool {
        status
            .get("Self")
            .and_then(|node| node.get("TailscaleIPs"))
            .and_then(|ips| ips.as_array())
            .is_some_and(|ips| {
                ips.iter()
                    .filter_map(|value| value.as_str())
                    .filter_map(|value| value.parse::<IpAddr>().ok())
                    .any(|value| value == ip)
            })
    }

    async fn listen(endpoint: &Endpoint, tailnet: &Tailnet, expected: EndpointId) -> Result<()> {
        let incoming = endpoint.accept().await.ok_or("listener closed")?;
        let connection = incoming.await?;
        let result = async {
            if connection.remote_id() != expected {
                return Err("unexpected engine identity; refusing LocalAPI authorization".into());
            }
            let _grant = tailnet.authorize(&connection).await?;
            let (mut send, mut recv) = connection.accept_bi().await?;
            let mut challenge = [0u8; 16];
            recv.read_exact(&mut challenge).await?;
            send.write_all(&challenge).await?;
            // The final acknowledgement proves the other host completed its
            // own LocalAPI authorization and received our authorized response.
            let mut ack = [0u8; 1];
            recv.read_exact(&mut ack).await?;
            if ack != [1] {
                return Err("invalid authorization acknowledgement".into());
            }
            send.write_all(&ack).await?;
            // Wait for the dialer to receive the final acknowledgement before
            // closing; otherwise close can discard already queued stream data.
            connection.closed().await;
            Ok(())
        }
        .await;
        connection.close(0u32.into(), b"acceptance complete");
        result
    }

    async fn dial(connection: &Connection, tailnet: &Tailnet) -> Result<()> {
        let _grant = tailnet.authorize(connection).await?;
        let (mut send, mut recv) = connection.open_bi().await?;
        let challenge = *Uuid::new_v4().as_bytes();
        send.write_all(&challenge).await?;
        let mut echoed = [0u8; 16];
        recv.read_exact(&mut echoed).await?;
        if echoed != challenge {
            return Err("the authorized peer returned a different challenge".into());
        }
        send.write_all(&[1]).await?;
        let mut ack = [0u8; 1];
        recv.read_exact(&mut ack).await?;
        if ack != [1] {
            return Err("invalid final acknowledgement".into());
        }
        Ok(())
    }
}
