//! Start an optional device agent, manage it locally or connect an approved application.
use std::{
    env, fs,
    io::{self, BufRead, Write},
    path::Path,
};
use terminal_engine_remote::{
    EndpointAddr,
    device::{self, Config, Control, Device, DeviceClient, registry},
    generate_key, read_key,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "terminal-engine-device init DIR | serve DIR [CONFIG.json] | panel DIR | control DIR\n  app-key KEY | app CONTROL.json KEY | backup DIR BACKUP | rotate DIR BACKUP | recover DIR BACKUP\n  relay CONFIG.json (requires --features relay-server)\ncontrol and app read one JSON command per line on stdin";

#[tokio::main]
async fn main() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    match args.as_slice() {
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
        ["relay", path] => device::relay::run(Path::new(path)).await?,
        ["app", address, key] => commands(Path::new(address), Path::new(key)).await?,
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
