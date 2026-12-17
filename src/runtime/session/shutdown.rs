use super::Session;
use crate::{Error, ErrorKind, ProcessTermination, Result};
use std::time::Duration;
#[cfg(feature = "pty")]
use std::time::Instant;

/// Signal whole process groups by default, never a reused numeric process ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShutdownSignalMode {
    #[default]
    ProcessGroup,
    /// On Linux before 6.9, signal only pinned shell and foreground leaders.
    /// This weaker fallback cannot terminate their descendants as a group.
    /// Other platforms reject this mode.
    ProcessGroupWithLeaderFallback,
}

/// Deadlines for an explicit owned-session shutdown. Neither deadline discards output.
#[derive(Clone, Copy, Debug)]
pub struct ShutdownOptions {
    /// Allow hangup handlers to finish before killing the owned process groups.
    pub grace_period: Duration,
    /// Maximum time spent in `shutdown_and_drain`, including the grace period.
    pub timeout: Duration,
}

impl Default for ShutdownOptions {
    fn default() -> Self {
        Self {
            grace_period: Duration::from_millis(250),
            timeout: Duration::from_secs(1),
        }
    }
}

/// A timeout leaves the session, queued output, and shutdown deadline intact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownOutcome {
    pub termination: Option<ProcessTermination>,
    pub output_drained: bool,
    pub timed_out: bool,
}

fn unsupported() -> Error {
    Error::new(ErrorKind::Unsupported, "shutdown requires an owned PTY")
}

impl Session {
    pub(crate) fn shutdown_complete(&self) -> bool {
        #[cfg(feature = "pty")]
        if self.shutdown.is_some() {
            return false;
        }
        self.termination().is_some() && self.output_drained()
    }

    /// Hang up the owned process groups without blocking or discarding output.
    /// Service `tick` and `next_deadline` to escalate and apply final output.
    /// Repeated requests can shorten, but never extend, the grace period.
    /// Linux requires pidfd process-group signaling (Linux 6.9 or later).
    /// On macOS, group signaling stops when the direct child is reaped.
    pub fn request_shutdown(&mut self, grace_period: Duration) -> Result<()> {
        self.request_shutdown_with_mode(grace_period, ShutdownSignalMode::ProcessGroup)
    }

    /// Explicitly allow weaker Linux leader-only signaling on older kernels.
    /// An existing shutdown retains its original mode; requests cannot downgrade it.
    pub fn request_shutdown_with_mode(
        &mut self,
        grace_period: Duration,
        mode: ShutdownSignalMode,
    ) -> Result<()> {
        #[cfg(feature = "pty")]
        {
            let deadline = Instant::now()
                .checked_add(grace_period)
                .ok_or_else(|| Error::invalid("shutdown grace period is too large"))?;
            let pty = self.pty.as_ref().ok_or_else(unsupported)?;
            if let Some(shutdown) = &mut self.shutdown {
                if shutdown.mode() != mode {
                    return Err(Error::new(
                        ErrorKind::Rejected,
                        "shutdown signaling mode cannot change after shutdown starts",
                    ));
                }
                shutdown.shorten(deadline);
            } else {
                self.shutdown = Some(pty.request_shutdown(deadline, mode)?);
            }
            // A deadline alone must wake an already-sleeping scheduler.
            pty.wake();
            Ok(())
        }
        #[cfg(not(feature = "pty"))]
        {
            let _ = (grace_period, mode);
            Err(unsupported())
        }
    }

    /// Hang up, escalate, and apply final PTY bytes with event-driven waits.
    /// This does not replace the host waker or release the retained VT state.
    /// Timeout is an outcome, not cancellation: callers can continue servicing.
    /// A native parse of one already-started transport buffer is atomic.
    pub fn shutdown_and_drain(&mut self, options: ShutdownOptions) -> Result<ShutdownOutcome> {
        self.shutdown_and_drain_with_mode(options, ShutdownSignalMode::ProcessGroup)
    }

    /// Single-session blocking drain with an explicit signaling policy.
    /// Use scheduler coordination instead when siblings need fair owner-thread service.
    pub fn shutdown_and_drain_with_mode(
        &mut self,
        options: ShutdownOptions,
        mode: ShutdownSignalMode,
    ) -> Result<ShutdownOutcome> {
        #[cfg(feature = "pty")]
        let deadline = Instant::now()
            .checked_add(options.timeout)
            .ok_or_else(|| Error::invalid("shutdown timeout is too large"))?;
        self.request_shutdown_with_mode(options.grace_period, mode)?;
        #[cfg(feature = "pty")]
        loop {
            // Subscribe before checking state, so output and exit cannot lose an edge.
            let generation = self.pty.as_ref().unwrap().activity_generation();
            self.service_shutdown()?;
            let mut turn = self.begin_output_turn();
            while turn.has_remaining() && Instant::now() < deadline {
                if !turn.consume(self)? {
                    break;
                }
                self.service_shutdown()?;
            }
            self.finish_tick()?;
            let termination = self.termination();
            let output_drained = self.output_drained();
            let complete = termination.is_some() && output_drained && self.shutdown.is_none();
            if complete || Instant::now() >= deadline {
                return Ok(ShutdownOutcome {
                    termination,
                    output_drained,
                    timed_out: !complete,
                });
            }
            if self.pending_output_bytes() != 0 {
                continue;
            }
            let wake_at = self.next_deadline().map_or(deadline, |at| at.min(deadline));
            self.pty
                .as_ref()
                .unwrap()
                .wait_for_activity(generation, wake_at);
        }
        #[cfg(not(feature = "pty"))]
        unreachable!("request_shutdown rejects non-PTY sessions")
    }

    #[cfg(feature = "pty")]
    pub(super) fn service_shutdown(&mut self) -> Result<()> {
        if self.shutdown.as_ref().is_some_and(|shutdown| {
            Instant::now() >= shutdown.deadline()
                || (self.termination().is_some() && self.output_drained())
        }) {
            self.shutdown
                .as_ref()
                .unwrap()
                .kill(self.pty.as_ref().unwrap())?;
            self.shutdown = None;
        }
        Ok(())
    }
}

#[cfg(all(test, not(feature = "pty")))]
#[test]
fn replay_shutdown_is_unsupported_without_pty() {
    let mut session = Session::replay(Default::default()).unwrap();
    let error = session
        .shutdown_and_drain(ShutdownOptions::default())
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
}
