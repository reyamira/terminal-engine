mod shutdown;

use anyhow::{Context, Result, bail};
use std::{
    future::IntoFuture,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    time::Duration,
};
use terminal_engine_browser_host::{Gateway, Limits, session::Session};

const HELP: &str = "\
Usage: terminal-engine-browser-host --token-file PATH [OPTIONS] -- COMMAND [ARGS]

The host binds to loopback only. The token file must remain private.
Options use decimal integers. Byte limits include UTF-8 encoded bytes.

  --port N                     Loopback port (default 0: select a free port)
  --token-file PATH            Required authentication token file
  --max-peers N                Attached/attaching peers (default 8; 1..128)
  --max-pending-inputs N       Concurrent input writes (default 32; 1..1024)
  --max-receipts N             Retained input receipts (default 1024; 1..65536)
  --max-message-bytes N        Incoming JSON/frame bytes (default 65536; 256..4194304)
  --max-input-bytes N          Encoded PTY input bytes (default 16384; 1..1048576)
  --max-columns N              Viewport columns (default 240; 1..512)
  --max-rows N                 Viewport rows (default 120; 1..256)
  --graphics-storage-bytes N   Decoded image storage (default 8388608; 1..268435456)
  --graphics-inline-bytes N    Decoded RGBA bytes/frame (default 8388608; 0..33554432)
  --max-image-edge N           Image width/height (default 2048; 1..8192)
  --max-graphics-placements N  Inline placements/frame (default 128; 0..1024)
  --max-viewport-pixels N      Pixels per browser canvas (default 4194304; 1..16777216)
  --max-frame-bytes N          Outgoing frame JSON bytes (default 16777216; 1024..67108864)
  --help, -h                  Show this help

Input bytes must not exceed message bytes. Pending inputs must not exceed receipts.
Zero inline bytes or placements disables inline graphics delivery.
The initial viewport is 80x24, reduced to fit the configured bounds.
An oversized frame closes the peer connection; the host never sends a partial frame.";

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut port = 0;
    let mut token_file = None;
    let mut command = Vec::new();
    let mut limits = Limits::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            "--port" => {
                port = args
                    .next()
                    .context("--port needs a number")?
                    .parse::<u16>()?
            }
            "--token-file" => {
                token_file = Some(PathBuf::from(
                    args.next().context("--token-file needs a path")?,
                ))
            }
            "--" => {
                command.extend(args);
                break;
            }
            "--max-peers"
            | "--max-pending-inputs"
            | "--max-receipts"
            | "--max-message-bytes"
            | "--max-input-bytes"
            | "--max-columns"
            | "--max-rows"
            | "--graphics-storage-bytes"
            | "--graphics-inline-bytes"
            | "--max-image-edge"
            | "--max-graphics-placements"
            | "--max-viewport-pixels"
            | "--max-frame-bytes" => {
                let value = args
                    .next()
                    .with_context(|| format!("{arg} needs a number"))?;
                match arg.as_str() {
                    "--max-peers" => limits.max_peers = value.parse()?,
                    "--max-pending-inputs" => limits.max_pending_inputs = value.parse()?,
                    "--max-receipts" => limits.max_receipts = value.parse()?,
                    "--max-message-bytes" => limits.max_message_bytes = value.parse()?,
                    "--max-input-bytes" => limits.max_input_bytes = value.parse()?,
                    "--max-columns" => limits.max_columns = value.parse()?,
                    "--max-rows" => limits.max_rows = value.parse()?,
                    "--graphics-storage-bytes" => limits.graphics_storage_bytes = value.parse()?,
                    "--graphics-inline-bytes" => limits.graphics_inline_bytes = value.parse()?,
                    "--max-image-edge" => limits.max_image_edge = value.parse()?,
                    "--max-graphics-placements" => {
                        limits.max_graphics_placements = value.parse()?
                    }
                    "--max-viewport-pixels" => limits.max_viewport_pixels = value.parse()?,
                    "--max-frame-bytes" => limits.max_frame_bytes = value.parse()?,
                    _ => unreachable!(),
                }
            }
            _ => bail!("unknown option: {arg}\n{HELP}"),
        }
    }
    limits.validate()?;
    if command.is_empty() {
        bail!("a command after -- is required");
    }
    let token_file = token_file.context("--token-file is required")?;
    let session = Session::spawn_with_limits(
        command,
        80.min(limits.max_columns),
        24.min(limits.max_rows),
        limits,
    )?;
    let listener =
        tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await?;
    let gateway = Gateway::with_limits(session, token_file, listener.local_addr()?, limits)?;
    println!("http://{}/live.html", listener.local_addr()?);
    let (shutdown_started, shutdown_received) = tokio::sync::oneshot::channel();
    let server = axum::serve(listener, gateway.router())
        .with_graceful_shutdown(async move {
            let _ = shutdown_received.await;
        })
        .into_future();
    tokio::pin!(server);
    let (server_result, signal_result) = tokio::select! {
        result = &mut server => (Some(result), Ok(())),
        result = shutdown::signal() => (None, result),
    };
    gateway.shutdown();
    if let Some(result) = server_result {
        return result.context("serve browser gateway");
    }
    let _ = shutdown_started.send(());
    // Open HTTP requests must not keep the process alive indefinitely.
    match tokio::time::timeout(Duration::from_secs(5), &mut server).await {
        Ok(result) => result?,
        Err(_) => eprintln!("shutdown deadline reached; closing remaining connections"),
    }
    signal_result?;
    Ok(())
}
