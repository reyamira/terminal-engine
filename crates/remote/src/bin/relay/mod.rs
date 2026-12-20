//! Operator commands for the private relay. No management port or external supervisor.
mod control;
mod fleet;
mod state;
mod tls;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use control::{Change, Request};
use nix::unistd::{self, Uid, User};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use terminal_engine_remote::device::relay::{self, Config, LiveRelay};

const DEADLINE: Duration = Duration::from_secs(15);
const LIMIT: usize = 1024 * 1024;

#[derive(Parser)]
#[command(
    bin_name = "terminal-engine-device relay manage",
    about = "Manage private relay deployments on this host"
)]
enum Command {
    /// Snapshot the configuration and TLS files without contacting the probe.
    Stage {
        state: PathBuf,
        config: PathBuf,
        #[arg(long)]
        probe_url: String,
        #[arg(long)]
        ca_file: Option<PathBuf>,
    },
    /// Select the first release while the relay is stopped.
    Bootstrap { state: PathBuf, release: String },
    /// Run the relay with a private management socket.
    Serve { state: PathBuf },
    /// Check the active generation and its pinned HTTPS endpoint.
    Health { state: PathBuf },
    /// Load a staged release and verify it.
    Apply { state: PathBuf, release: String },
    /// Restore a release without increasing admission.
    Rollback {
        state: PathBuf,
        release: Option<String>,
    },
    /// Complete an interrupted deployment while stopped.
    Recover { state: PathBuf, release: String },
    /// Rotate certificates without changing admission, listeners or trust roots.
    Renew {
        state: PathBuf,
        #[arg(long)]
        certificate: PathBuf,
        #[arg(long)]
        private_key: PathBuf,
        /// Require an exclusive lock instead of contacting a live relay.
        #[arg(long)]
        offline: bool,
    },
    /// ACME deploy hook. Reads RENEWED_LINEAGE if no PEM directory is supplied.
    Acme {
        state: PathBuf,
        lineage: Option<PathBuf>,
        /// Replace the certificate only if the supervisor is stopped.
        #[arg(long)]
        offline: bool,
    },
    /// Coordinate staged releases across local relay instances.
    Fleet { manifest: PathBuf },
}

pub(super) fn run(args: &[&str]) -> Result<()> {
    let command = Command::parse_from(std::iter::once("manage").chain(args.iter().copied()));
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_all();
    let result = match command {
        Command::Acme {
            state,
            lineage,
            offline,
        } => {
            let directory = lineage
                .or_else(|| env::var_os("RENEWED_LINEAGE").map(PathBuf::from))
                .context("set RENEWED_LINEAGE or supply the certificate directory")?;
            let certificate = state::read(&directory.join("fullchain.pem"), false)?;
            let key = state::read(&directory.join("privkey.pem"), true)?;
            // Read root-owned PEMs first. Never open the operator's state, create
            // temporary key copies, or start runtime threads with root privileges.
            if Uid::effective().is_root() {
                let name = env::var("RELAY_USER").or_else(|error| match error {
                    env::VarError::NotPresent => Ok("terminal-engine-relay".to_owned()),
                    other => Err(other),
                })?;
                let user = User::from_name(&name)?.context("unknown relay account")?;
                ensure!(!user.uid.is_root(), "relay account cannot be root");
                unistd::setgroups(&[])?;
                unistd::setgid(user.gid)?;
                unistd::setuid(user.uid)?;
            }
            runtime
                .build()?
                .block_on(renew(&state, &certificate, &key, offline))?
        }
        other => runtime.build()?.block_on(dispatch(other))?,
    };
    if !result.is_null() {
        println!("{result}");
    }
    Ok(())
}

async fn dispatch(command: Command) -> Result<Value> {
    match command {
        Command::Stage {
            state,
            config,
            probe_url,
            ca_file,
        } => {
            let id = state::stage(
                &state::open(&state)?,
                &config,
                &probe_url,
                ca_file.as_deref(),
            )
            .await?;
            Ok(json!({"release": id}))
        }
        Command::Bootstrap { state, release } => initialize(&state, &release, false).await,
        Command::Recover { state, release } => initialize(&state, &release, true).await,
        Command::Serve { state } => {
            control::serve(&state::open(&state)?).await?;
            Ok(Value::Null)
        }
        Command::Health { state } => control::call(&state::open(&state)?, Request::Status).await,
        Command::Apply { state, release } => {
            let state = state::open(&state)?;
            let change = Change {
                expected: state::current(&state)?,
                release,
            };
            control::call(&state, Request::Apply(change)).await
        }
        Command::Rollback { state, release } => {
            let state = state::open(&state)?;
            let expected = state::current(&state)?;
            let release = match release {
                Some(id) => id,
                None => state::previous(&state)?,
            };
            control::call(&state, Request::Rollback(Change { expected, release })).await
        }
        Command::Renew {
            state,
            certificate,
            private_key,
            offline,
        } => {
            renew(
                &state,
                &state::read(&certificate, false)?,
                &state::read(&private_key, true)?,
                offline,
            )
            .await
        }
        Command::Fleet { manifest } => fleet::deploy(&manifest).await,
        Command::Acme { .. } => unreachable!("ACME runs before runtime startup"),
    }
}

async fn initialize(path: &Path, id: &str, recover: bool) -> Result<Value> {
    state::initialize(&state::open(path)?, id, recover).await?;
    Ok(json!({"release": id, "offline": true}))
}

async fn renew(path: &Path, certificate: &[u8], key: &[u8], offline: bool) -> Result<Value> {
    let state = state::open(path)?;
    let _lock = offline.then(|| state::lock(&state)).transpose()?;
    state::ensure_clean(&state)?;
    let expected = state::current(&state)?;
    let release = state::renewal(&state, &expected, certificate, key).await?;
    if !offline {
        return control::call(&state, Request::Apply(Change { expected, release })).await;
    }
    state::pending(&state, &expected, &release)?;
    state::activate(&state, &release)?;
    state::remember(&state, &expected)?;
    state::clear_pending(&state)?;
    Ok(json!({"release": release, "offline": true}))
}

#[cfg(test)]
fn test_identity() -> (String, String) {
    let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    (identity.cert.pem(), identity.signing_key.serialize_pem())
}
