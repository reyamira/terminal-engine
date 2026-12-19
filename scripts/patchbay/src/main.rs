//! Isolated, opt-in tests. No libtest runtime may start before userns bootstrap.
//! Run: cargo run --manifest-path scripts/patchbay/Cargo.toml -- --require
//! Exit 77 means missing platform support when --require is supplied.

#[cfg(target_os = "linux")]
mod controlled;

#[cfg(target_os = "linux")]
mod relay;

#[cfg(target_os = "linux")]
mod topology;

fn main() -> std::process::ExitCode {
    let mut require = false;
    let mut case = "all";
    let mut quick = false;
    let mut rounds = None;
    let mut profile = "all";
    let mut direction = "symmetric";
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--require" => require = true,
            "--quick" => quick = true,
            "--rounds" => {
                rounds = match args.next().and_then(|value| value.parse::<usize>().ok()) {
                    Some(value @ 1..=100) => Some(value),
                    _ => {
                        eprintln!("--rounds requires an integer between 1 and 100");
                        return std::process::ExitCode::from(2);
                    }
                };
            }
            "--profile" => {
                profile = match args.next().as_deref() {
                    Some("all") => "all",
                    Some("delay-jitter") => "delay-jitter",
                    Some("random-loss") => "random-loss",
                    Some("burst-loss") => "burst-loss",
                    Some("reorder-duplicate") => "reorder-duplicate",
                    Some("bottleneck") => "bottleneck",
                    _ => {
                        eprintln!(
                            "--profile requires all, delay-jitter, random-loss, burst-loss, reorder-duplicate, or bottleneck"
                        );
                        return std::process::ExitCode::from(2);
                    }
                };
            }
            "--direction" => {
                direction = match args.next().as_deref() {
                    Some("symmetric") => "symmetric",
                    Some("client-send") => "client-send",
                    Some("host-send") => "host-send",
                    _ => {
                        eprintln!("--direction requires symmetric, client-send, or host-send");
                        return std::process::ExitCode::from(2);
                    }
                };
            }
            "controlled" => case = "controlled",
            "outage" => case = "outage",
            "migration" => case = "migration",
            "relay" => case = "relay",
            "multi-relay" => case = "multi-relay",
            "shaped" => case = "shaped",
            "all" => case = "all",
            "--help" | "-h" => {
                println!(
                    "Usage: terminal-engine-patchbay [--require] [all|outage|migration|shaped|controlled|relay|multi-relay]"
                );
                println!("relay tests direct/relay recovery and multiple local relay failures.");
                println!(
                    "shaped migrates a live PTY across NATs with delay, loss, and a rate cap."
                );
                println!(
                    "multi-relay tests candidate fallback and event-driven failed-home recovery."
                );
                println!(
                    "controlled runs numbered input, an exact read-only observer, and transfers across repeated NAT transitions."
                );
                println!(
                    "Controlled options: --quick --rounds N --profile NAME --direction symmetric|client-send|host-send"
                );
                println!(
                    "Profiles: delay-jitter, random-loss, burst-loss, reorder-duplicate, bottleneck, all."
                );
                println!("Requires Linux user/mount/network namespaces and namespace");
                println!("CAP_NET_ADMIN, CAP_NET_RAW, CAP_SYS_ADMIN; ip, nft, tc, sch_netem,");
                println!("sch_tbf, /bin/sh, stty, and usable devpts.");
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
    run(
        require,
        case,
        quick,
        rounds.unwrap_or(if quick { 2 } else { 4 }),
        profile,
        direction,
    )
}

fn skip(require: bool, reason: impl std::fmt::Display) -> std::process::ExitCode {
    eprintln!("SKIP patchbay: {reason}");
    std::process::ExitCode::from(if require { 77 } else { 0 })
}

#[cfg(not(target_os = "linux"))]
fn run(
    require: bool,
    _case: &str,
    _quick: bool,
    _rounds: usize,
    _profile: &str,
    _direction: &str,
) -> std::process::ExitCode {
    skip(
        require,
        "Linux user, mount, and network namespaces are required",
    )
}

#[cfg(target_os = "linux")]
fn run(
    require: bool,
    case: &str,
    quick: bool,
    rounds: usize,
    profile: &str,
    direction: &str,
) -> std::process::ExitCode {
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
            if case == "controlled" || case == "all" {
                controlled::run(&lab, quick, rounds, profile, direction).await?;
            }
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
