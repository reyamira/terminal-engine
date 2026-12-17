//! Explicit shutdown retains stable Linux group identities independently of reaping.
use super::Pty;
use crate::ShutdownSignalMode;
use nix::sys::signal::Signal;
use std::time::Instant;
#[cfg(target_os = "linux")]
use std::{os::fd::OwnedFd, sync::Arc};

pub(crate) struct Shutdown {
    deadline: Instant,
    mode: ShutdownSignalMode,
    #[cfg(target_os = "linux")]
    shell: Option<Arc<OwnedFd>>,
    #[cfg(target_os = "linux")]
    job: Option<Arc<OwnedFd>>,
}

impl Shutdown {
    pub(crate) fn mode(&self) -> ShutdownSignalMode {
        self.mode
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(crate) fn shorten(&mut self, deadline: Instant) {
        self.deadline = self.deadline.min(deadline);
    }

    #[cfg(target_os = "linux")]
    fn signal(&self, signal: Signal) -> crate::Result<()> {
        for handle in [&self.job, &self.shell].into_iter().flatten() {
            match super::lifecycle::shutdown::signal_group(handle, signal) {
                Err(error)
                    if self.mode == ShutdownSignalMode::ProcessGroupWithLeaderFallback
                        && error.kind() == crate::ErrorKind::Unsupported =>
                {
                    super::lifecycle::shutdown::signal_leader(handle, signal)?;
                }
                result => result?,
            }
        }
        Ok(())
    }

    pub(crate) fn kill(&self, pty: &Pty) -> crate::Result<()> {
        #[cfg(target_os = "linux")]
        {
            let _ = pty;
            self.signal(Signal::SIGKILL)
        }
        #[cfg(target_os = "macos")]
        pty.signal_reserved_group(Signal::SIGKILL)
    }
}

impl Pty {
    pub(crate) fn request_shutdown(
        &self,
        deadline: Instant,
        mode: ShutdownSignalMode,
    ) -> crate::Result<Shutdown> {
        #[cfg(not(target_os = "linux"))]
        if mode != ShutdownSignalMode::ProcessGroup {
            return Err(crate::Error::new(
                crate::ErrorKind::Unsupported,
                "pinned leader fallback is supported only on Linux",
            ));
        }
        let shutdown = Shutdown {
            deadline,
            mode,
            #[cfg(target_os = "linux")]
            shell: self.group_handle.clone(),
            #[cfg(target_os = "linux")]
            job: super::lifecycle::shutdown::foreground(&self.master, self.pid).map(Arc::new),
        };
        #[cfg(target_os = "linux")]
        shutdown.signal(Signal::SIGHUP)?;
        #[cfg(target_os = "macos")]
        self.signal_reserved_group(Signal::SIGHUP)?;
        Ok(shutdown)
    }

    #[cfg(target_os = "macos")]
    fn signal_reserved_group(&self, signal: Signal) -> crate::Result<()> {
        use nix::{errno::Errno, sys::signal::killpg, unistd::Pid};
        use std::sync::atomic::Ordering;
        // A reaper disables numeric signaling before it can release the PID.
        let reaping = self.process_gate.lock().unwrap();
        if !*reaping && self.exit.load(Ordering::Acquire) == -1 {
            match killpg(Pid::from_raw(self.pid as i32), signal) {
                Ok(()) | Err(Errno::ESRCH) => {}
                Err(error) => return Err(std::io::Error::from(error).into()),
            }
        }
        Ok(())
    }
}
