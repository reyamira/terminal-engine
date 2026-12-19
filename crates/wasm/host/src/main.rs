use anyhow::{Context, Result, bail};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
};
use terminal_engine_browser_host::{Gateway, session::Session};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut port = 0;
    let mut token_file = None;
    let mut command = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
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
            _ => bail!(
                "usage: terminal-engine-browser-host --token-file PATH [--port N] -- COMMAND [ARGS]"
            ),
        }
    }
    if command.is_empty() {
        bail!("a command after -- is required");
    }
    let token_file = token_file.context("--token-file is required")?;
    let session = Session::spawn(command, 80, 24)?;
    let listener =
        tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await?;
    let gateway = Gateway::new(session, token_file, listener.local_addr()?)?;
    println!("http://{}/live.html", listener.local_addr()?);
    let shutdown_gateway = gateway.clone();
    axum::serve(listener, gateway.router())
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            shutdown_gateway.shutdown();
        })
        .await?;
    Ok(())
}
