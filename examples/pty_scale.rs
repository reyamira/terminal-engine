//! Real PTY transport comparison: `pty_scale [--endurance] <backend> <count> [shards]`.
//! One flat numeric JSON record; CPU and resources exclude child processes.
//! Backend IDs: default=-1, dedicated=0, sharded=6.
//! Endurance runs lifecycle workloads and released-owner measurements in one process.
//! Use scripts/pty-endurance.py for on-demand resource budgets and orphan checks.
#[path = "pty_scale/endurance.rs"]
mod endurance;
#[path = "pty_scale/metrics.rs"]
mod metrics;
#[path = "pty_scale/workload.rs"]
mod workload;

use metrics::{Metrics, Resources, Usage};
use std::{
    collections::HashMap,
    process::Command,
    time::{Duration, Instant},
};
use terminal_engine::{
    Result, Scheduler, SessionId, SessionOptions,
    transport::{self, Backend},
};
use workload::{Pending, Request};

fn backend(name: &str) -> Result<(Option<Backend>, i32)> {
    Ok(match name {
        "default" => (None, -1),
        "dedicated" => (Some(Backend::Dedicated), 0),
        "sharded" => (Some(Backend::Sharded), 6),
        _ => return Err("expected default, dedicated or sharded".into()),
    })
}

fn scenario(
    scheduler: &mut Scheduler,
    ids: &mut [SessionId],
    metrics: &mut Metrics,
    prefix: &str,
    rounds: usize,
    probes_only: bool,
    request: impl Fn(usize) -> Option<Request>,
) -> Result<()> {
    let mut wall = Duration::ZERO;
    let mut bytes = 0;
    let mut latencies = Vec::with_capacity(rounds * ids.len());
    for _ in 0..rounds {
        let result = workload::round(scheduler, ids, &request)?;
        wall += result.elapsed;
        bytes += result.bytes;
        latencies.extend(if probes_only {
            result.probes
        } else {
            result.completions
        });
        // Move each workload to another PTY; no fixed peer gets preferential service.
        let rotation = (ids.len() / rounds).max(1) % ids.len();
        ids.rotate_left(rotation);
    }
    metrics.number(&format!("{prefix}_rounds"), rounds as f64);
    metrics.number(&format!("{prefix}_bytes"), bytes as f64);
    metrics.duration(&format!("{prefix}_wall_us"), wall);
    metrics.number(
        &format!("{prefix}_mib_s"),
        bytes as f64 / 1_048_576.0 / wall.as_secs_f64(),
    );
    metrics.latencies(prefix, &mut latencies);
    Ok(())
}

fn benchmark(
    backend: Option<Backend>,
    backend_id: i32,
    count: usize,
    trim: bool,
) -> Result<Metrics> {
    let executable = std::env::current_exe()?;
    let mut metrics = Metrics::default();
    metrics.number("schema_version", 2);
    metrics.number("backend", backend_id);
    metrics.number("sessions", count as f64);
    metrics.number("burst_bytes", workload::BURST as f64);
    metrics.number("malloc_trim", u32::from(trim));
    metrics.resources("baseline", Resources::read()?);

    let startup = Instant::now();
    let mut scheduler = Scheduler::default();
    let mut ids = Vec::with_capacity(count);
    let mut pending = HashMap::with_capacity(count);
    for _ in 0..count {
        let mut command = Command::new(&executable);
        command.arg("--child");
        let sent = Instant::now();
        let spawn = || scheduler.spawn_command(SessionOptions::default(), command);
        let id = match backend {
            Some(backend) => transport::with_backend(backend, spawn),
            None => spawn(),
        }?;
        ids.push(id);
        pending.insert(
            id,
            Pending {
                sent,
                remaining: 1,
                probe: false,
            },
        );
    }
    metrics.duration("spawn_wall_us", startup.elapsed());
    let mut ready = workload::complete(&mut scheduler, pending, startup)?;
    metrics.duration("startup_wall_us", startup.elapsed());
    metrics.latencies("startup", &mut ready.completions);
    drop(ready);
    // Warm every path before idle/resource measurements, as in the baseline.
    workload::round(&mut scheduler, &ids, |_| Some(Request::Probe))?;
    metrics.resources("idle", Resources::read()?);
    let before = Usage::read()?;
    let wall = workload::idle(&mut scheduler, Duration::from_millis(100))?;
    metrics.usage("idle", before, Usage::read()?, wall);

    let before = Usage::read()?;
    let active = Instant::now();
    // One interactive PTY while all other PTYs remain completely idle.
    scenario(
        &mut scheduler,
        &mut ids,
        &mut metrics,
        "single",
        12,
        true,
        |index| (index == 0).then_some(Request::Probe),
    )?;
    // Preserve the old all-peer probe baseline, distinct from a single user.
    scenario(
        &mut scheduler,
        &mut ids,
        &mut metrics,
        "parallel_probe",
        12,
        true,
        |_| Some(Request::Probe),
    )?;
    let busy_peers = usize::from(count > 1);
    for (prefix, busy, bulk, rounds, windows) in [
        ("mixed", busy_peers, Request::Nul, 12, 3),
        ("half_busy", count / 2, Request::Nul, 4, 2),
        ("printable_mixed", busy_peers, Request::Printable, 12, 3),
        ("escape_mixed", busy_peers, Request::Escape, 12, 3),
    ] {
        let before = Usage::read()?;
        let active = Instant::now();
        let mut bytes = 0;
        let mut busy_bytes = 0;
        let mut busy_completions = 0;
        let mut probes = Vec::with_capacity(rounds * (count - busy));
        for _ in 0..windows {
            let result = workload::mixed(&mut scheduler, &ids, busy, bulk, rounds / windows)?;
            bytes += result.round.bytes;
            busy_bytes += result.busy_bytes;
            busy_completions += result.busy_completions;
            probes.extend(result.round.probes);
            // Exercise different shard placements without changing live owners.
            ids.rotate_left(count.div_ceil(windows) % count);
        }
        let wall = active.elapsed();
        metrics.usage(prefix, before, Usage::read()?, wall);
        metrics.number(&format!("{prefix}_busy_peers"), busy as f64);
        metrics.number(&format!("{prefix}_rounds"), rounds as f64);
        metrics.number(&format!("{prefix}_windows"), windows as f64);
        metrics.number(&format!("{prefix}_bytes"), bytes as f64);
        metrics.number(
            &format!("{prefix}_mib_s"),
            bytes as f64 / 1_048_576.0 / wall.as_secs_f64(),
        );
        metrics.number(
            &format!("{prefix}_probe_window_busy_bytes"),
            busy_bytes as f64,
        );
        metrics.number(
            &format!("{prefix}_busy_completions"),
            busy_completions as f64,
        );
        metrics.latencies(prefix, &mut probes);
    }
    scenario(
        &mut scheduler,
        &mut ids,
        &mut metrics,
        "nul",
        4,
        false,
        |_| Some(Request::Nul),
    )?;
    // Parser-heavy throughput uses the same bytes per PTY, with one batch each
    // to keep the scaled comparison short even with hundreds of sessions.
    scenario(
        &mut scheduler,
        &mut ids,
        &mut metrics,
        "printable",
        1,
        false,
        |_| Some(Request::Printable),
    )?;
    scenario(
        &mut scheduler,
        &mut ids,
        &mut metrics,
        "escape",
        1,
        false,
        |_| Some(Request::Escape),
    )?;
    metrics.usage("active", before, Usage::read()?, active.elapsed());
    metrics.resources("active", Resources::read()?);

    let before = Usage::read()?;
    let shutdown = Instant::now();
    let mut exited = workload::exit(&mut scheduler, &ids)?;
    metrics.duration("exit_wall_us", exited.elapsed);
    metrics.latencies("exit", &mut exited.completions);
    let teardown = Instant::now();
    drop(scheduler);
    metrics.duration("teardown_us", teardown.elapsed());
    metrics.duration("shutdown_us", shutdown.elapsed());
    metrics.usage("shutdown", before, Usage::read()?, shutdown.elapsed());
    drop(exited);
    drop(ids);
    metrics.released("final", trim)?;
    Ok(metrics)
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let name = args.next().ok_or("missing backend")?;
    let endurance = name == "--endurance";
    let name = if endurance {
        args.next().ok_or("missing endurance backend")?
    } else {
        name
    };
    if name == "--child" {
        return workload::child();
    }
    let (backend, backend_id) = backend(&name)?;
    let count = args
        .next()
        .ok_or("missing session count")?
        .parse::<usize>()
        .map_err(|_| "invalid session count")?;
    let limit = args
        .next()
        .map(|n| n.parse::<usize>().map_err(|_| "invalid shard count"))
        .transpose()?;
    if count == 0
        || args.next().is_some()
        || limit.is_some_and(|n| !(1..=64).contains(&n) || backend == Some(Backend::Dedicated))
    {
        return Err(
            "usage: pty_scale <default|dedicated|sharded> <positive count> [shards: 1..64 for default/sharded]"
                .into(),
        );
    }
    let cycles = std::env::var("PTY_SCALE_CYCLES")
        .map(|value| value.parse::<usize>())
        .unwrap_or(Ok(1))
        .map_err(|_| "invalid PTY_SCALE_CYCLES")?;
    if cycles == 0 {
        return Err("PTY_SCALE_CYCLES must be positive".into());
    }
    let trim = metrics::trim_requested()?;
    if endurance {
        let run = || endurance::run(backend, backend_id, count, cycles, trim);
        return match limit {
            Some(n) => transport::with_shard_limit(n, run),
            None => run(),
        };
    }
    for cycle in 0..cycles {
        let run = || benchmark(backend, backend_id, count, trim);
        let mut result = match limit {
            Some(n) => transport::with_shard_limit(n, run),
            None => run(),
        }?;
        result.number("shard_limit", limit.unwrap_or(0) as f64);
        result.number("cpus", std::thread::available_parallelism()?.get() as f64);
        result.number("endurance_cycles", cycles as f64);
        result.number("endurance_cycle", cycle as f64);
        result.print()?;
    }
    Ok(())
}
