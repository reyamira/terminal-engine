use super::Scheduler;
use crate::{Error, Result, SessionId, ShutdownOptions, ShutdownOutcome, ShutdownSignalMode};
use std::time::Duration;
use web_time::Instant;

/// A fixed set of shutdown requests. Sessions remain owned and serviced by the scheduler.
/// Dropping this handle does not cancel shutdown or discard output.
#[derive(Debug)]
pub struct SchedulerShutdown {
    deadline: Instant,
    requests: Vec<(SessionId, Result<()>)>,
}

/// Current shutdown state. Removed sessions are not reported as successfully drained.
#[derive(Debug)]
pub struct SchedulerShutdownStatus {
    pub sessions: Vec<(SessionId, ShutdownOutcome)>,
    pub missing: Vec<SessionId>,
    pub complete: bool,
    pub timed_out: bool,
}

impl SchedulerShutdown {
    /// Absolute timeout for this coordination handle, not cancellation of its requests.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Every request result, including unsupported transports and signaling failures.
    pub fn requests(&self) -> &[(SessionId, Result<()>)] {
        &self.requests
    }

    /// Arm this deadline in an external owner loop alongside normal readiness notifications.
    pub fn next_deadline(&self, scheduler: &Scheduler) -> Instant {
        scheduler
            .next_deadline()
            .map_or(self.deadline, |at| at.min(self.deadline))
    }

    /// Remaining caller timeout for `Scheduler::wait`, which also observes native deadlines.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

impl Scheduler {
    /// Request shutdown for all current sessions without waiting or parsing output.
    /// One failed request never prevents a sibling's request. Inspect `requests` for failures.
    /// Continue normal `service` turns and readiness waits; never drain sessions serially.
    ///
    /// ```
    /// # use terminal_engine::{Scheduler, ShutdownOptions};
    /// # fn stop(scheduler: &mut Scheduler) -> terminal_engine::Result<()> {
    /// let shutdown = scheduler.request_shutdown_all(ShutdownOptions::default())?;
    /// // Reject or present request errors before waiting for successful completion.
    /// for (_, result) in shutdown.requests() {
    ///     result.as_ref().map_err(Clone::clone)?;
    /// }
    /// loop {
    ///     for update in scheduler.service() {
    ///         if let Some(error) = update.error { return Err(error); }
    ///     }
    ///     let status = scheduler.shutdown_status(&shutdown);
    ///     if status.complete || status.timed_out { break; }
    ///     scheduler.wait(Some(shutdown.remaining()));
    /// }
    /// # Ok(()) }
    /// ```
    /// New sessions are excluded. Removed sessions remain visible as missing in the status.
    pub fn request_shutdown_all(&mut self, options: ShutdownOptions) -> Result<SchedulerShutdown> {
        self.request_shutdown_all_with_mode(options, ShutdownSignalMode::ProcessGroup)
    }

    /// Opt into weaker, pinned leader-only signaling on Linux before 6.9.
    pub fn request_shutdown_all_with_mode(
        &mut self,
        options: ShutdownOptions,
        mode: ShutdownSignalMode,
    ) -> Result<SchedulerShutdown> {
        let now = Instant::now();
        let deadline = now
            .checked_add(options.timeout)
            .ok_or_else(|| Error::invalid("shutdown timeout is too large"))?;
        now.checked_add(options.grace_period)
            .ok_or_else(|| Error::invalid("shutdown grace period is too large"))?;
        let ids: Vec<_> = self.ids().collect();
        let requests = ids
            .into_iter()
            .map(|id| {
                let (_, result) = self
                    .with_session(id, |session| {
                        session.request_shutdown_with_mode(options.grace_period, mode)
                    })
                    .expect("shutdown requests run on the session owner thread");
                (id, result)
            })
            .collect();
        Ok(SchedulerShutdown { deadline, requests })
    }

    /// Read completion without blocking, parsing, replacing wakers, or hiding service errors.
    /// A timeout retains queued output and escalation deadlines for continued service.
    /// Handle normal `SessionUpdate::error` values; failed service remains session-local.
    pub fn shutdown_status(&self, shutdown: &SchedulerShutdown) -> SchedulerShutdownStatus {
        let expired = Instant::now() >= shutdown.deadline;
        let mut complete = true;
        let mut sessions = Vec::with_capacity(shutdown.requests.len());
        let mut missing = Vec::new();
        for (id, request) in &shutdown.requests {
            if request.is_err() {
                complete = false;
                continue;
            }
            let Some(session) = self.session(*id) else {
                complete = false;
                missing.push(*id);
                continue;
            };
            let finished = session.shutdown_complete();
            complete &= finished;
            sessions.push((
                *id,
                ShutdownOutcome {
                    termination: session.termination(),
                    output_drained: session.output_drained(),
                    timed_out: expired && !finished,
                },
            ));
        }
        SchedulerShutdownStatus {
            sessions,
            missing,
            complete,
            timed_out: expired && !complete,
        }
    }
}
