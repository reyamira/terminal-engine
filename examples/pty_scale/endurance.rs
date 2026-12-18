//! On-demand lifecycle checks. Samples stay inside one live process, after owner release.
use super::metrics::Metrics;
use terminal_engine::{Result, transport::Backend};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::{
        metrics::Resources,
        workload::{self, Pending},
    };
    use nix::{
        errno::Errno,
        poll::{PollFd, PollFlags, PollTimeout, poll},
        sys::wait::{WaitPidFlag, waitpid},
        unistd::Pid,
    };
    use std::{
        collections::HashMap,
        os::fd::{AsFd, OwnedFd},
        process::Command,
        time::{Duration, Instant},
    };
    use terminal_engine::{
        Scheduler, SessionId, SessionOptions, TransportBudget, TransportLimits, transport,
    };

    const OUTPUT_LIMIT: u64 = 4096;

    struct Batch {
        scheduler: Scheduler,
        ids: Vec<SessionId>,
        monitors: Vec<(Pid, OwnedFd)>,
        budget: TransportBudget,
    }

    impl Batch {
        fn spawn(backend: Option<Backend>, count: usize, ready: bool) -> Result<Self> {
            let mut batch = Self {
                scheduler: Scheduler::default(),
                ids: Vec::with_capacity(count),
                monitors: Vec::with_capacity(count),
                budget: TransportBudget::default(),
            };
            let executable = std::env::current_exe()?;
            let start = Instant::now();
            let mut pending = HashMap::with_capacity(count);
            for _ in 0..count {
                let mut command = Command::new(&executable);
                command.arg("--child");
                let spawn = || {
                    batch
                        .scheduler
                        .spawn_command(SessionOptions::default(), command)
                };
                let id = match backend {
                    Some(backend) => transport::with_backend(backend, spawn),
                    None => spawn(),
                }?;
                batch.ids.push(id);
                batch
                    .scheduler
                    .with_session(id, |session| -> Result<()> {
                        session.set_transport_limits(TransportLimits {
                            output_bytes: Some(OUTPUT_LIMIT),
                            ..Default::default()
                        })?;
                        session.set_transport_budget(batch.budget.clone())
                    })
                    .ok_or("endurance session disappeared")?
                    .1?;
                let pid = batch
                    .scheduler
                    .session(id)
                    .unwrap()
                    .info()
                    .pid
                    .ok_or("missing PTY pid")?;
                let monitor = rustix::process::pidfd_open(
                    rustix::process::Pid::from_raw(pid as i32).ok_or("invalid PTY pid")?,
                    rustix::process::PidfdFlags::empty(),
                )
                .map_err(std::io::Error::from)?;
                batch.monitors.push((Pid::from_raw(pid as i32), monitor));
                pending.insert(
                    id,
                    Pending {
                        sent: Instant::now(),
                        remaining: 1,
                        probe: false,
                    },
                );
            }
            if ready {
                workload::complete(&mut batch.scheduler, pending, start)?;
            }
            Ok(batch)
        }

        fn release(mut self) -> Result<()> {
            // Cover explicit removal and whole-scheduler cancellation with live peers.
            for &id in self.ids.iter().step_by(2) {
                drop(
                    self.scheduler
                        .remove(id)
                        .ok_or("endurance session disappeared")?,
                );
            }
            drop(self.scheduler);
            for (pid, monitor) in &self.monitors {
                let mut fds = [PollFd::new(monitor.as_fd(), PollFlags::POLLIN)];
                let result = loop {
                    match poll(&mut fds, PollTimeout::ZERO) {
                        Err(Errno::EINTR) => continue,
                        result => break result.map_err(std::io::Error::from)?,
                    }
                };
                if result != 1
                    || !fds[0]
                        .revents()
                        .is_some_and(|flags| flags.contains(PollFlags::POLLIN))
                {
                    return Err("PTY child survived owner release".into());
                }
                match waitpid(*pid, Some(WaitPidFlag::WNOHANG)) {
                    Err(Errno::ECHILD) => {}
                    _ => return Err("PTY child was not reaped before owner release".into()),
                }
            }
            let usage = self.budget.diagnostics();
            if usage.input_bytes != 0 || usage.input_spool_bytes != 0 || usage.output_bytes != 0 {
                return Err("transport admission bytes survived owner release".into());
            }
            Ok(())
        }
    }

    fn cycle(backend: Option<Backend>, count: usize, pause: Duration) -> Result<Metrics> {
        let mut metrics = Metrics::default();
        let start = Instant::now();
        let mut batch = Batch::spawn(backend, count, true)?;
        // Admit only a quarter of the queues at once. All peers must still
        // drain: shared-capacity competition must not strand a slow consumer.
        let output_budget = OUTPUT_LIMIT * count.div_ceil(4) as u64;
        batch.budget.set_limits(TransportLimits {
            output_bytes: Some(output_budget),
            ..Default::default()
        });
        let sent = Instant::now();
        let mut pending = HashMap::with_capacity(count);
        for &id in &batch.ids {
            workload::send(&mut batch.scheduler, id, b"b\n")?;
            pending.insert(
                id,
                Pending {
                    sent,
                    remaining: workload::BURST,
                    probe: false,
                },
            );
        }
        let mut completed = workload::complete_paced(&mut batch.scheduler, pending, sent, pause)?;
        for &id in &batch.ids {
            let stats = batch
                .scheduler
                .session(id)
                .unwrap()
                .output_buffer_stats()
                .ok_or("missing PTY output statistics")?;
            if stats.backpressure_events == 0 || stats.queued_bytes != 0 {
                return Err("slow consumer did not backpressure and drain every PTY".into());
            }
        }
        metrics.number("slow_bytes", completed.bytes as f64);
        metrics.number("slow_output_budget_bytes", output_budget as f64);
        metrics.number("slow_backpressured_sessions", count as f64);
        metrics.latencies("slow", &mut completed.completions);
        workload::exit(&mut batch.scheduler, &batch.ids)?;
        batch.release()?;

        let mut batch = Batch::spawn(backend, count, true)?;
        for &id in &batch.ids {
            workload::send(&mut batch.scheduler, id, b"f\n")?;
        }
        let deadline = Instant::now() + workload::TIMEOUT;
        loop {
            // Intentionally withhold consumer service. There is no public full-queue
            // event; this bounded pacing loop observes diagnostics without draining.
            std::thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
            let mut full = 0;
            for &id in &batch.ids {
                let session = batch.scheduler.session(id).unwrap();
                let diagnostics = session.transport_diagnostics()?;
                if diagnostics.usage.output_bytes > OUTPUT_LIMIT {
                    return Err("PTY output exceeded its admission limit".into());
                }
                if !session.is_alive() {
                    return Err("flood child exited before cancellation".into());
                }
                full += usize::from(diagnostics.usage.output_bytes == OUTPUT_LIMIT);
            }
            if full == count {
                break;
            }
            if Instant::now() >= deadline {
                return Err("flood consumers did not reach output backpressure".into());
            }
        }
        // Flood children never read again. Retain both input and spool work at cancellation.
        let input = vec![b'p'; workload::BURST * 2];
        for &id in &batch.ids {
            workload::send(&mut batch.scheduler, id, &input)?;
            let usage = batch
                .scheduler
                .session(id)
                .unwrap()
                .transport_diagnostics()?
                .usage;
            if usage.input_bytes == 0 || usage.input_spool_bytes == 0 {
                return Err("cancellation did not retain pending PTY input and spool work".into());
            }
        }
        metrics.resources("active", Resources::read()?);
        metrics.number("cancel_backpressured_sessions", count as f64);
        metrics.number("cancel_input_bytes", (input.len() * count) as f64);
        drop(input);
        let cancel = Instant::now();
        batch.release()?;
        metrics.duration("cancel_wall_us", cancel.elapsed());

        // Cancel newly created children before the first owner-thread service.
        Batch::spawn(backend, count, false)?.release()?;
        metrics.number("created_sessions", (count * 3) as f64);
        metrics.number("reaped_sessions", (count * 3) as f64);
        metrics.duration("cycle_wall_us", start.elapsed());
        Ok(metrics)
    }

    pub fn run(
        backend: Option<Backend>,
        backend_id: i32,
        count: usize,
        cycles: usize,
        trim: bool,
    ) -> Result<()> {
        let warmups = std::env::var("PTY_ENDURANCE_WARMUPS")
            .unwrap_or_else(|_| "2".into())
            .parse::<usize>()
            .map_err(|_| "invalid PTY_ENDURANCE_WARMUPS")?;
        let pause_ms = std::env::var("PTY_ENDURANCE_PAUSE_MS")
            .unwrap_or_else(|_| "2".into())
            .parse::<u64>()
            .map_err(|_| "invalid PTY_ENDURANCE_PAUSE_MS")?;
        if warmups == 0 || !(1..=1000).contains(&pause_ms) {
            return Err(
                "endurance requires positive warmups and pause milliseconds in 1..1000".into(),
            );
        }
        let pause = Duration::from_millis(pause_ms);
        let initial = Resources::read()?;
        for _ in 0..warmups {
            cycle(backend, count, pause)?;
        }
        let baseline = Resources::read()?;
        for index in 0..cycles {
            let mut metrics = cycle(backend, count, pause)?;
            metrics.number("endurance_schema_version", 1);
            metrics.number("backend", backend_id);
            metrics.number("sessions", count as f64);
            metrics.number("endurance_cycle", index as f64);
            metrics.number("endurance_cycles", cycles as f64);
            metrics.number("warmups", warmups as f64);
            metrics.number("pause_ms", pause_ms as f64);
            metrics.number("output_limit_bytes", OUTPUT_LIMIT as f64);
            metrics.number("malloc_trim", u32::from(trim));
            metrics.resources("initial", initial);
            metrics.resources("baseline", baseline);
            metrics.released("final", trim)?;
            metrics.print()?;
        }
        Ok(())
    }
}

pub fn run(
    backend: Option<Backend>,
    backend_id: i32,
    count: usize,
    cycles: usize,
    trim: bool,
) -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::run(backend, backend_id, count, cycles, trim);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (backend, backend_id, count, cycles, trim);
        Err("PTY endurance process-lifetime checks require Linux".into())
    }
}
