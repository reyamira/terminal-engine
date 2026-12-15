//! Compare the same owned PTY workload with and without `shared-io`.
//! Excludes startup from timing. Process statistics exclude benchmark children.
use std::{
    collections::HashMap,
    io::{Read, Write},
    process::Command,
    time::{Duration, Instant},
};
use terminal_engine::{Result, Scheduler, SessionId, SessionOptions};

const BURST: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

fn cpu_time() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes a single initialized timespec on success.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) },
        0
    );
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

// One request per PTY. Completion means all expected bytes reached the VT,
// not just that a worker woke up. No shell prompt or line discipline echo.
fn round(
    scheduler: &mut Scheduler,
    ids: &[SessionId],
    bursts: usize,
    ready: bool,
) -> Result<(Duration, Vec<Duration>)> {
    let mut pending = HashMap::with_capacity(ids.len());
    let mut probes = Vec::with_capacity(ids.len() - bursts);
    let start = Instant::now();
    for (index, &id) in ids.iter().enumerate() {
        let burst = index < bursts;
        pending.insert(id, (Instant::now(), if burst { BURST } else { 1 }, burst));
        if !ready {
            scheduler
                .with_session(id, |s| s.send(if burst { b"b\n" } else { b"p\n" }))
                .unwrap()
                .1?;
        }
    }
    let deadline = start + TIMEOUT;
    while !pending.is_empty() {
        let now = Instant::now();
        if now >= deadline || !scheduler.wait(Some(deadline - now)) {
            return Err("PTY benchmark timed out".into());
        }
        for update in scheduler.service() {
            if let Some(error) = update.error {
                return Err(error);
            }
            if !update.alive {
                return Err("benchmark child exited early".into());
            }
            if update.bytes_consumed == 0 {
                continue;
            }
            let (sent, remaining, burst) = pending.get_mut(&update.id).expect("unexpected output");
            *remaining = remaining
                .checked_sub(update.bytes_consumed)
                .expect("excess output");
            if *remaining == 0 {
                if !*burst {
                    probes.push(sent.elapsed());
                }
                pending.remove(&update.id);
            }
        }
    }
    Ok((start.elapsed(), probes))
}

fn child() -> Result<()> {
    use nix::sys::termios::{SetArg, cfmakeraw, tcgetattr, tcsetattr};
    let stdin = std::io::stdin();
    let mut attrs = tcgetattr(&stdin).map_err(std::io::Error::from)?;
    cfmakeraw(&mut attrs);
    tcsetattr(&stdin, SetArg::TCSANOW, &attrs).map_err(std::io::Error::from)?;
    let mut input = stdin.lock();
    let mut output = std::io::stdout().lock();
    let mut op = [0; 1];
    output.write_all(b"r")?;
    output.flush()?;
    while input.read(&mut op)? != 0 {
        match op[0] {
            b'b' => output.write_all(&[0; BURST])?,
            b'p' => output.write_all(b"x")?,
            b'\n' => continue,
            _ => return Err("unexpected request".into()),
        }
        output.flush()?;
    }
    Ok(())
}

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--child") {
        return child();
    }
    let executable = std::env::current_exe()?;
    let n = std::env::args()
        .nth(1)
        .map_or(16, |s| s.parse::<usize>().expect("session count"));
    assert!(n >= 2);
    let mut scheduler = Scheduler::default();
    let mut ids = Vec::with_capacity(n);
    for _ in 0..n {
        let mut child = Command::new(&executable);
        child.arg("--child");
        ids.push(scheduler.spawn_command(SessionOptions::default(), child)?);
    }
    round(&mut scheduler, &ids, 0, true)?;
    round(&mut scheduler, &ids, 0, false)?;
    println!("sessions={n} shared={}", cfg!(feature = "shared-io"));
    #[cfg(target_os = "linux")]
    for line in std::fs::read_to_string("/proc/self/status")?
        .lines()
        .filter(|s| {
            s.starts_with("Threads:") || s.starts_with("VmRSS:") || s.starts_with("VmSize:")
        })
    {
        println!("{line}");
    }
    // The fixed window measures idle CPU, not child readiness.
    let cpu = cpu_time();
    let idle = Instant::now();
    let deadline = idle + Duration::from_millis(100);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if !scheduler.wait(Some(left)) {
            break;
        }
        for update in scheduler.service() {
            if let Some(error) = update.error {
                return Err(error);
            }
        }
    }
    println!(
        "idle_cpu_us={} idle_wall_us={}",
        (cpu_time() - cpu).as_micros(),
        idle.elapsed().as_micros()
    );
    for bursts in [0, 1, n] {
        let rounds = if bursts == n { 4 } else { 12 };
        let mut probes = Vec::new();
        let mut elapsed = Duration::ZERO;
        for _ in 0..rounds {
            let (time, samples) = round(&mut scheduler, &ids, bursts, false)?;
            elapsed += time;
            probes.extend(samples);
            ids.rotate_left(1);
        }
        if probes.is_empty() {
            println!(
                "bulk_mib_s={:.1}",
                (rounds * n * BURST) as f64 / 1048576.0 / elapsed.as_secs_f64()
            );
        } else {
            probes.sort_unstable();
            println!(
                "busy_peers={bursts} probe_p50_us={} probe_p95_us={} probe_max_us={}",
                probes[probes.len() / 2].as_micros(),
                probes[probes.len() * 95 / 100].as_micros(),
                probes.last().unwrap().as_micros()
            );
        }
    }
    let start = Instant::now();
    drop(scheduler);
    println!("shutdown_us={}", start.elapsed().as_micros());
    Ok(())
}
