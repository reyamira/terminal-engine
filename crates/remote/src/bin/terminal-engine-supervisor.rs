//! Separate long-lived PTY owner. Never daemonizes itself: run `serve` under a
//! process manager, independently of the device daemon and interactive apps.
use serde::Deserialize;
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
};
use terminal_engine_remote::{
    Capture, EndpointId, Host, SessionId,
    supervisor::{self, Lifetime, Supervisor, SupervisorClient},
};

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;
const USAGE: &str = "terminal-engine-supervisor init DIR DEVICE_ID\n  serve DIR CONFIG.json | inspect DIR | republish DIR DEVICE_CONTROL.json SESSION_ID...\n  withdraw DIR | stop DIR\nCONFIG: {\"commands\":[[\"/bin/sh\"]],\"lifetime\":{\"policy\":\"until_stopped\"}}\nOptional CONFIG: history, recording (false by default), delivery_store (requires delivery-store), local_apps, limits.\nlocal_apps: {\"APP_PUBLIC_ID\":{\"access\":{\"write\":true,\"history\":false,\"files\":false}}}\nlimits: {\"control_connections\":16,\"pending_requests\":8,\"local_apps\":64,\"local_server\":{\"connections\":32,\"auxiliary_streams\":4}}\nNo automatic publication. Approve the printed publisher ID on the device first.\nUse inspect to select sessions, then republish with the current private device control file.\nFor local-only apps, configure local_apps and use the pinned local address returned by inspect.\nClient exits never stop sessions. stop, handled signals and lifetime expiry release owned PTYs.\nAbrupt supervisor death can leave children running. On Linux, run serve as the main\nprocess of a systemd service: KillMode=control-group, SendSIGKILL=yes, TimeoutStopSec=5s.\nDescendants must not be allowed to leave the service cgroup.\nOn macOS, launchd process-group cleanup does not cover PTYs in new sessions;\nthis program provides no equivalent crash-cleanup guarantee.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    commands: Vec<Vec<String>>,
    lifetime: Lifetime,
    #[serde(default)]
    history: bool,
    #[serde(default)]
    recording: bool,
    #[cfg(feature = "delivery-store")]
    delivery_store: Option<std::path::PathBuf>,
    /// Map application public IDs to terminal-only device-format grants.
    #[serde(default)]
    local_apps: std::collections::HashMap<EndpointId, terminal_engine_remote::device::Grant>,
    #[serde(default)]
    limits: supervisor::Limits,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    match args.as_slice() {
        ["init", directory, device] => {
            let device: EndpointId = device.parse()?;
            let identity = supervisor::initialize(Path::new(directory), device)?;
            println!("{}", serde_json::to_string(&identity)?);
        }
        ["serve", directory, config] => serve(Path::new(directory), Path::new(config)).await?,
        ["inspect", directory] => {
            let client = SupervisorClient::open(Path::new(directory)).await?;
            println!("{}", serde_json::to_string(&client.status().await?)?);
            client.close().await;
        }
        ["republish", directory, device, sessions @ ..] if !sessions.is_empty() => {
            let address = supervisor::read_device_address(Path::new(device))?;
            let sessions = sessions
                .iter()
                .map(|session| {
                    serde_json::from_value::<SessionId>(serde_json::Value::String(
                        (*session).into(),
                    ))
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let client = SupervisorClient::open(Path::new(directory)).await?;
            println!(
                "{}",
                serde_json::to_string(&client.republish(address, sessions).await?)?
            );
            client.close().await;
        }
        ["withdraw", directory] => {
            let client = SupervisorClient::open(Path::new(directory)).await?;
            println!("{}", serde_json::to_string(&client.withdraw().await?)?);
            client.close().await;
        }
        ["stop", directory] => {
            let client = SupervisorClient::open(Path::new(directory)).await?;
            client.stop().await?;
            client.close().await;
        }
        ["--help" | "-h"] => println!("{USAGE}"),
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

async fn serve(directory: &Path, config: &Path) -> Result<()> {
    let config: Config = serde_json::from_slice(&fs::read(config)?)?;
    if config.commands.is_empty() || config.commands.len() > 256 {
        return Err("select 1 to 256 commands".into());
    }
    let prepared = Supervisor::prepare_with_limits(
        directory,
        config.lifetime,
        config.local_apps,
        config.limits,
    )?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let capture = Capture {
        history: config.history,
        recording: config.recording,
    };
    #[cfg(feature = "delivery-store")]
    let delivery = config
        .delivery_store
        .map(|path| terminal_engine_remote::delivery::Store::open(path, Default::default()))
        .transpose()?;
    #[cfg(feature = "delivery-store")]
    let host = if let Some(store) = &delivery {
        Host::with_delivery(
            capture.launches(&config.commands)?,
            capture.recording,
            store.clone(),
        )?
    } else {
        Host::from_commands(&config.commands, capture)?
    };
    #[cfg(not(feature = "delivery-store"))]
    let host = Host::from_commands(&config.commands, capture)?;
    let mut supervisor = prepared.start(host).await?;
    println!("{}", serde_json::to_string(supervisor.discovery())?);
    io::stdout().flush()?;
    let result: Result<()> = tokio::select! {
        signal = tokio::signal::ctrl_c() => signal.map_err(Into::into),
        _ = terminate.recv() => Ok(()),
        result = supervisor.stopped() => result.map_err(Into::into),
    };
    let shutdown = supervisor.shutdown().await;
    #[cfg(feature = "delivery-store")]
    let flushed = delivery.map(|store| store.flush()).transpose();
    result?;
    shutdown?;
    #[cfg(feature = "delivery-store")]
    flushed?;
    Ok(())
}
