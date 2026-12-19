use anyhow::{Context, Result};
use iroh::{
    Endpoint,
    endpoint::{Connection, Incoming, RecvStream, SendStream},
};
use std::{net::SocketAddr, time::Duration};
use terminal_engine_remote::{EndpointAddr, EndpointId};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    task::JoinSet,
};

pub(super) const ALPN: &[u8] = b"terminal-engine/browser-tunnel/1";
const MAX_CONNECTIONS: usize = 16;
// Only setup and final delivery have deadlines. Idle browser sockets do not poll.
const SETUP_DEADLINE: Duration = Duration::from_secs(5);
const DRAIN_DEADLINE: Duration = Duration::from_secs(3);

pub(super) fn validate_loopback(address: SocketAddr) -> Result<()> {
    anyhow::ensure!(
        address.ip().is_loopback(),
        "tunnel address must be loopback"
    );
    anyhow::ensure!(
        address.port() != 0,
        "tunnel requires an explicit nonzero port"
    );
    Ok(())
}

pub(super) fn validate_companion(address: SocketAddr) -> Result<()> {
    validate_loopback(address)?;
    anyhow::ensure!(
        address.ip() == std::net::Ipv4Addr::LOCALHOST,
        "companion must listen on 127.0.0.1 for the gateway origin policy"
    );
    Ok(())
}

// Closing also releases a connection if setup, copying, or its owning task fails.
struct Connected(Connection);
impl Drop for Connected {
    fn drop(&mut self) {
        self.0.close(0u32.into(), b"tunnel ended");
    }
}

pub(super) async fn serve(
    endpoint: &Endpoint,
    peer: EndpointId,
    gateway: SocketAddr,
) -> Result<()> {
    validate_loopback(gateway)?;
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { return Ok(()); };
                if tasks.len() >= MAX_CONNECTIONS {
                    incoming.refuse();
                    continue;
                }
                tasks.spawn(async move {
                    if let Err(error) = accept(incoming, peer, gateway).await {
                        eprintln!("browser tunnel: {error:#}");
                    }
                });
            }
        }
    }
}

async fn accept(incoming: Incoming, peer: EndpointId, gateway: SocketAddr) -> Result<()> {
    // Never accept 0-RTT data or open TCP before authenticating the pinned peer.
    let connection = Connected(tokio::time::timeout(SETUP_DEADLINE, incoming).await??);
    anyhow::ensure!(connection.0.remote_id() == peer, "unpaired companion");
    anyhow::ensure!(connection.0.alpn() == ALPN, "unsupported tunnel protocol");
    let (socket, tx, rx) = tokio::time::timeout(SETUP_DEADLINE, async {
        let (mut tx, mut rx) = connection.0.accept_bi().await?;
        let mut port = [0; 2];
        rx.read_exact(&mut port).await?;
        // Only the port is negotiated. A peer can never supply a destination.
        anyhow::ensure!(
            u16::from_be_bytes(port) == gateway.port(),
            "loopback ports differ"
        );
        let socket = TcpStream::connect(gateway).await?;
        tx.write_all(&[0]).await?;
        Ok::<_, anyhow::Error>((socket, tx, rx))
    })
    .await
    .context("tunnel setup timed out")??;
    forward(socket, tx, rx).await
}

pub(super) async fn companion(
    endpoint: &Endpoint,
    host: EndpointAddr,
    listener: TcpListener,
) -> Result<()> {
    let listen = listener.local_addr()?;
    validate_companion(listen)?;
    anyhow::ensure!(!host.is_empty(), "host needs an explicit route");
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { return Ok(()); };
                // A companion is not a reverse tunnel or an Iroh server.
                incoming.refuse();
            }
            accepted = listener.accept() => {
                let (socket, _) = accepted?;
                if tasks.len() >= MAX_CONNECTIONS {
                    drop(socket);
                    continue;
                }
                let endpoint = endpoint.clone();
                let host = host.clone();
                tasks.spawn(async move {
                    if let Err(error) = connect(&endpoint, host, listen.port(), socket).await {
                        eprintln!("browser companion: {error:#}");
                    }
                });
            }
        }
    }
}

async fn connect(
    endpoint: &Endpoint,
    host: EndpointAddr,
    port: u16,
    socket: TcpStream,
) -> Result<()> {
    let peer = host.id;
    let connection =
        Connected(tokio::time::timeout(SETUP_DEADLINE, endpoint.connect(host, ALPN)).await??);
    anyhow::ensure!(connection.0.remote_id() == peer, "unexpected host identity");
    anyhow::ensure!(connection.0.alpn() == ALPN, "unsupported tunnel protocol");
    let (tx, rx) = tokio::time::timeout(SETUP_DEADLINE, async {
        let (mut tx, mut rx) = connection.0.open_bi().await?;
        tx.write_all(&port.to_be_bytes()).await?;
        let mut ready = [255];
        rx.read_exact(&mut ready).await?;
        anyhow::ensure!(ready == [0], "host rejected tunnel");
        Ok::<_, anyhow::Error>((tx, rx))
    })
    .await
    .context("tunnel setup timed out")??;
    forward(socket, tx, rx).await
}

async fn forward(mut socket: TcpStream, mut tx: SendStream, mut rx: RecvStream) -> Result<()> {
    let (mut read, mut write) = socket.split();
    // Fixed-size copy buffers apply backpressure and preserve every HTTP byte.
    // Half-close independently, so a TCP request EOF does not truncate its response.
    let upstream = async {
        tokio::io::copy(&mut read, &mut tx).await?;
        tx.finish()?;
        Ok::<_, anyhow::Error>(())
    };
    let downstream = async {
        tokio::io::copy(&mut rx, &mut write).await?;
        write.shutdown().await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(upstream, downstream)?;
    // QUIC connection close can discard buffered data. Wait for peer delivery first.
    let stopped = tokio::time::timeout(DRAIN_DEADLINE, tx.stopped()).await??;
    anyhow::ensure!(stopped.is_none(), "peer stopped tunnel delivery");
    Ok(())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
