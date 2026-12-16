//! Explicit shutdown retains stable Linux group identities independently of reaping.
use super::Pty;
use nix::sys::signal::Signal;
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
use std::time::Instant;

pub(crate) struct Shutdown {
    deadline: Instant,
    #[cfg(target_os = "linux")]
    shell: Option<OwnedFd>,
    #[cfg(target_os = "linux")]
    job: Option<OwnedFd>,
}

impl Shutdown {
    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(crate) fn shorten(&mut self, deadline: Instant) {
        self.deadline = self.deadline.min(deadline);
    }

    #[cfg(target_os = "linux")]
    fn signal(&self, signal: Signal) -> crate::Result<()> {
        for handle in [&self.job, &self.shell].into_iter().flatten() {
            super::lifecycle::shutdown::signal_group(handle, signal)?;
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
    pub(crate) fn request_shutdown(&self, deadline: Instant) -> crate::Result<Shutdown> {
        let shutdown = Shutdown {
            deadline,
            #[cfg(target_os = "linux")]
            shell: self
                .group_handle
                .as_ref()
                .map(OwnedFd::try_clone)
                .transpose()?,
            #[cfg(target_os = "linux")]
            job: super::lifecycle::shutdown::foreground(&self.master, self.pid),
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
