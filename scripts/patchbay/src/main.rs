//! Isolated, opt-in tests. No libtest runtime may start before userns bootstrap.
//! Run: cargo run --manifest-path scripts/patchbay/Cargo.toml -- --require
//! Exit 77 means missing platform support when --require is supplied.

#[cfg(target_os = "linux")]
mod relay;

#[cfg(target_os = "linux")]
mod topology;

fn main() -> std::process::ExitCode {
    let mut require = false;
    let mut case = "all";
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--require" => require = true,
            "outage" => case = "outage",
            "migration" => case = "migration",
            "relay" => case = "relay",
            "multi-relay" => case = "multi-relay",
            "shaped" => case = "shaped",
            "all" => case = "all",
            "--help" | "-h" => {
                println!(
                    "Usage: terminal-engine-patchbay [--require] [all|outage|migration|shaped|relay|multi-relay]"
                );
                println!("relay tests direct/relay recovery and multiple local relay failures.");
                println!(
                    "shaped migrates a live PTY across NATs with delay, loss, and a rate cap."
                );
                println!(
                    "multi-relay tests candidate fallback and event-driven failed-home recovery."
                );
                println!("These are isolated network simulations, not real WAN tests.");
                println!("Missing Linux namespace, kernel, command, or PTY support prints SKIP.");
                println!("--require makes a skip exit with status 77 instead of 0.");
                return std::process::ExitCode::SUCCESS;
            }
            _ => {
                eprintln!("Unknown argument: {arg}");
                return std::process::ExitCode::from(2);
            }
        }
    }
    run(require, case)
}

fn skip(require: bool, reason: impl std::fmt::Display) -> std::process::ExitCode {
    eprintln!("SKIP patchbay: {reason}");
    std::process::ExitCode::from(if require { 77 } else { 0 })
}

#[cfg(not(target_os = "linux"))]
fn run(require: bool, _case: &str) -> std::process::ExitCode {
    skip(
        require,
        "Linux user, mount, and network namespaces are required",
    )
}

#[cfg(target_os = "linux")]
fn run(require: bool, case: &str) -> std::process::ExitCode {
    // This must precede every thread, including the Tokio runtime.
    if let Err(error) = topology::bootstrap() {
        return skip(require, format_args!("{error:#}"));
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("FAIL runtime: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    runtime.block_on(async {
        if case == "relay" || case == "multi-relay" {
            return match relay::run(case == "multi-relay").await {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("FAIL relay: {error:#}");
                    std::process::ExitCode::FAILURE
                }
            };
        }
        let lab = match topology::prepare().await {
            Ok(lab) => lab,
            Err(error) => return skip(require, format_args!("platform setup: {error:#}")),
        };
        let result = async {
            topology::run(&lab, case).await?;
            drop(lab);
            if case == "all" {
                relay::run(false).await?;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        match result {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("FAIL {case}: {error:#}");
                std::process::ExitCode::FAILURE
            }
        }
    })
}
