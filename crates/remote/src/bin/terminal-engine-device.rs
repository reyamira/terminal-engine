//! Start an optional device agent, manage it locally or connect an approved application.
use std::{
    env, fs,
    io::{self, BufRead, Write},
    path::Path,
};
use terminal_engine_remote::{
    EndpointAddr, Replica, Request,
    device::{self, Config, Control, Device, DeviceClient, Guest, registry},
    generate_key, read_key,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[cfg(feature = "relay-server")]
mod relay;

const USAGE: &str = "terminal-engine-device init DIR | serve DIR [CONFIG.json] | panel DIR | control DIR\n  app-key KEY | app CONTROL.json KEY | backup DIR BACKUP | rotate DIR BACKUP | recover DIR BACKUP\n  guest [RELAYS.json] (first stdin line: share ticket; then screen, watch, request-control, reconnect, claim, release, or Request JSON)\n  relay check CONFIG.json | relay serve CONFIG.json | relay manage --help (requires --features relay-server)\n    relay serve: SIGHUP reloads config/TLS; SIGUSR1 prints health; SIGINT/SIGTERM shuts down\ncontrol and app read one JSON command per line on stdin";

fn main() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    #[cfg(feature = "relay-server")]
    if let ["relay", "manage", rest @ ..] = args.as_slice() {
        // A root ACME hook drops privileges before Tokio starts worker threads.
        return Ok(relay::run(rest)?);
    }
    dispatch(&args)
}

#[tokio::main]
async fn dispatch(args: &[&str]) -> Result<()> {
    match args {
        ["init", dir] => {
            let dir = Path::new(dir);
            let _guard = device::lock(dir)?;
            registry::initialize(dir)?;
            println!("{}", read_key(&dir.join("device.key"))?.public());
        }
        ["app-key", path] => println!("{}", generate_key(Path::new(path))?),
        ["backup" | "rotate" | "recover", dir, backup] => {
            let (dir, backup) = (Path::new(dir), Path::new(backup));
            let _guard = device::lock(dir)?;
            match args[0] {
                "backup" => registry::backup(dir, backup)?,
                "rotate" => println!("{}", registry::rotate(dir, backup)?),
                _ => println!("{}", registry::recover(dir, backup)?),
            }
        }
        ["serve", dir] => serve(Path::new(dir), Config::default()).await?,
        ["serve", dir, path] => {
            serve(Path::new(dir), serde_json::from_slice(&fs::read(path)?)?).await?
        }
        ["panel", dir] => device::panel::run(Path::new(dir)).await?,
        #[cfg(feature = "relay-server")]
        ["relay", "check", path] => {
            let report = device::relay::preflight(Path::new(path)).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        #[cfg(feature = "relay-server")]
        ["relay", "serve", path] | ["relay", path] => device::relay::run(Path::new(path)).await?,
        ["app", address, key] => commands(Path::new(address), Path::new(key)).await?,
        ["guest"] => guest(Vec::new()).await?,
        ["guest", relays] => guest(serde_json::from_slice(&fs::read(relays)?)?).await?,
        ["control", dir] => {
            commands(
                &Path::new(dir).join("control.json"),
                &Path::new(dir).join("owner.key"),
            )
            .await?
        }
        ["--help"] | ["-h"] => println!("{USAGE}"),
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

async fn serve(dir: &Path, config: Config) -> Result<()> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let device = Device::start(dir, config).await?;
    println!("{}", serde_json::to_string(device.local_addr())?);
    io::stdout().flush()?;
    let failed = tokio::select! {
        signal=tokio::signal::ctrl_c()=>{signal?;false},
        _=term.recv()=>false,
        _=device.stopped()=>true,
    };
    device.shutdown().await?;
    if failed {
        return Err("device service stopped unexpectedly; check state before restarting".into());
    }
    Ok(())
}

async fn commands(address: &Path, key: &Path) -> Result<()> {
    let addr: EndpointAddr = serde_json::from_slice(&fs::read(address)?)?;
    let client = DeviceClient::new(addr, read_key(key)?).await?;
    for line in io::stdin().lock().lines() {
        let cmd: Control = serde_json::from_str(&line?)?;
        let result = client.call(cmd).await?;
        println!("{result}");
        io::stdout().flush()?;
    }
    client.close().await;
    Ok(())
}

async fn guest(relays: Vec<terminal_engine_remote::RelayUrl>) -> Result<()> {
    let mut lines = io::stdin().lock().lines();
    let ticket = lines
        .next()
        .ok_or("a share ticket is required on stdin")??;
    let guest = Guest::join(ticket.trim(), relays).await?;
    println!(
        "{}",
        serde_json::json!({"guest":guest.id(), "session":guest.session()})
    );
    io::stdout().flush()?;
    let mut replica = Replica::new();
    let result = async {
        for line in lines {
            let line = line?;
            let response: Result<serde_json::Value> = async {
                Ok(match line.trim() {
                    "request-control" => {
                        guest.request_control().await?;
                        serde_json::json!({"control_requested":true})
                    }
                    "reconnect" => {
                        guest.client().reconnect().await?;
                        serde_json::json!({"reconnected":true})
                    }
                    "screen" | "watch" => {
                        if line.trim() == "watch" {
                            replica.watch(guest.client()).await?;
                        } else {
                            replica.sync(guest.client()).await?;
                        }
                        serde_json::json!({"screen":replica.observation()?.visible_text})
                    }
                    command => {
                        let request = match command {
                            "claim" => Request::Claim,
                            "release" => Request::Release,
                            _ => serde_json::from_str(command)?,
                        };
                        serde_json::to_value(guest.client().call(request).await?)?
                    }
                })
            }
            .await;
            match response {
                Ok(value) => println!("{value}"),
                Err(error) => println!("{}", serde_json::json!({"error":error.to_string()})),
            }
            io::stdout().flush()?;
        }
        Ok(())
    }
    .await;
    guest.close().await;
    result
}
