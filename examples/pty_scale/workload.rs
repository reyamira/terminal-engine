use std::{
    collections::HashMap,
    io::{Read, Write},
    time::{Duration, Instant},
};
use terminal_engine::{Result, Scheduler, SessionId};

// Keep the original 64 KiB NUL workload for comparison with earlier runs.
pub const BURST: usize = 64 * 1024;
pub const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub enum Request {
    Probe,
    Nul,
    Printable,
    Escape,
}

impl Request {
    fn command(self) -> &'static [u8] {
        match self {
            Self::Probe => b"p\n",
            Self::Nul => b"b\n",
            Self::Printable => b"t\n",
            Self::Escape => b"e\n",
        }
    }

    fn bytes(self) -> usize {
        match self {
            Self::Probe => 1,
            _ => BURST,
        }
    }
}

pub struct Pending {
    pub sent: Instant,
    pub remaining: usize,
    pub probe: bool,
}

pub struct Round {
    pub elapsed: Duration,
    pub bytes: usize,
    pub completions: Vec<Duration>,
    pub probes: Vec<Duration>,
}

pub fn send(scheduler: &mut Scheduler, id: SessionId, bytes: &[u8]) -> Result<()> {
    scheduler
        .with_session(id, |session| session.send(bytes))
        .ok_or("benchmark session disappeared")?
        .1
}

pub fn wait(scheduler: &mut Scheduler, deadline: Instant) -> Result<()> {
    let left = deadline
        .checked_duration_since(Instant::now())
        .ok_or("PTY benchmark timed out")?;
    if !scheduler.wait(Some(left)) {
        return Err("PTY benchmark timed out".into());
    }
    Ok(())
}

// Completion means every expected byte reached the VT, not just a worker wake.
pub fn complete(
    scheduler: &mut Scheduler,
    mut pending: HashMap<SessionId, Pending>,
    start: Instant,
) -> Result<Round> {
    let bytes = pending.values().map(|entry| entry.remaining).sum();
    let mut result = Round {
        elapsed: Duration::ZERO,
        bytes,
        completions: Vec::with_capacity(pending.len()),
        probes: Vec::with_capacity(pending.len()),
    };
    let deadline = start + TIMEOUT;
    while !pending.is_empty() {
        wait(scheduler, deadline)?;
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
            let entry = pending
                .get_mut(&update.id)
                .ok_or("unexpected benchmark output")?;
            entry.remaining = entry
                .remaining
                .checked_sub(update.bytes_consumed)
                .ok_or("excess benchmark output")?;
            if entry.remaining == 0 {
                let latency = entry.sent.elapsed();
                result.completions.push(latency);
                if entry.probe {
                    result.probes.push(latency);
                }
                pending.remove(&update.id);
            }
        }
    }
    result.elapsed = start.elapsed();
    Ok(result)
}

pub fn round(
    scheduler: &mut Scheduler,
    ids: &[SessionId],
    request: impl Fn(usize) -> Option<Request>,
) -> Result<Round> {
    let mut pending = HashMap::with_capacity(ids.len());
    let start = Instant::now();
    for (index, &id) in ids.iter().enumerate() {
        if let Some(request) = request(index) {
            pending.insert(
                id,
                Pending {
                    sent: Instant::now(),
                    remaining: request.bytes(),
                    probe: matches!(request, Request::Probe),
                },
            );
            send(scheduler, id, request.command())?;
        }
    }
    complete(scheduler, pending, start)
}

pub fn idle(scheduler: &mut Scheduler, duration: Duration) -> Result<Duration> {
    // This fixed window measures idle CPU; it is not a readiness timer.
    let start = Instant::now();
    let deadline = start + duration;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if !scheduler.wait(Some(left)) {
            break;
        }
        for update in scheduler.service() {
            if let Some(error) = update.error {
                return Err(error);
            }
            if !update.alive || update.bytes_consumed != 0 {
                return Err("unexpected activity during idle measurement".into());
            }
        }
    }
    Ok(start.elapsed())
}

pub fn exit(scheduler: &mut Scheduler, ids: &[SessionId]) -> Result<Round> {
    let start = Instant::now();
    let mut pending = HashMap::with_capacity(ids.len());
    // Queue every exit before servicing notifications: one simultaneous batch.
    for &id in ids {
        pending.insert(id, Instant::now());
        send(scheduler, id, b"x\n")?;
    }
    let mut completions = Vec::with_capacity(ids.len());
    let deadline = start + TIMEOUT;
    while !pending.is_empty() {
        wait(scheduler, deadline)?;
        for update in scheduler.service() {
            if let Some(error) = update.error {
                return Err(error);
            }
            if update.bytes_consumed != 0 {
                return Err("unexpected output during exit measurement".into());
            }
            if !update.alive
                && let Some(sent) = pending.remove(&update.id)
            {
                if scheduler.session(update.id).unwrap().termination()
                    != Some(terminal_engine::ProcessTermination::Exited { code: 0 })
                {
                    return Err("benchmark child did not exit successfully".into());
                }
                completions.push(sent.elapsed());
            }
        }
    }
    Ok(Round {
        elapsed: start.elapsed(),
        bytes: 0,
        completions,
        probes: Vec::new(),
    })
}

pub fn child() -> Result<()> {
    use nix::sys::termios::{SetArg, cfmakeraw, tcgetattr, tcsetattr};
    let stdin = std::io::stdin();
    let mut attrs = tcgetattr(&stdin).map_err(std::io::Error::from)?;
    cfmakeraw(&mut attrs);
    tcsetattr(&stdin, SetArg::TCSANOW, &attrs).map_err(std::io::Error::from)?;
    let mut input = stdin.lock();
    let mut output = std::io::stdout().lock();
    let mut op = [0; 1];
    let nul = [0; BURST];
    let printable = [b'a'; BURST];
    let mut escape = [0; BURST];
    // Eight bytes per cell: SGR, printable character, then reset rendition.
    for chunk in escape.chunks_exact_mut(8) {
        chunk.copy_from_slice(b"\x1b[1mx\x1b[m");
    }
    output.write_all(b"r")?;
    output.flush()?;
    while input.read(&mut op)? != 0 {
        match op[0] {
            b'b' => output.write_all(&nul)?,
            b't' => output.write_all(&printable)?,
            b'e' => output.write_all(&escape)?,
            b'p' => output.write_all(b"x")?,
            b'x' => return Ok(()),
            b'\n' => continue,
            _ => return Err("unexpected benchmark request".into()),
        }
        output.flush()?;
    }
    Ok(())
}
