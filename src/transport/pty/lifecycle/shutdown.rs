//! The unreaped direct child reserves its own group ID. A different foreground
//! group needs a kernel handle: checking a numeric ID cannot prevent its reuse.
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, poll},
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    fs::File,
    os::fd::{AsFd, OwnedFd},
    time::Duration,
};
use web_time::Instant;

const GRACE: Duration = Duration::from_millis(500);

#[cfg(target_os = "linux")]
pub(crate) fn foreground(master: &File, session: u32) -> Option<OwnedFd> {
    use super::{foreground_group, watch_pid};
    let id = foreground_group(master, session).filter(|id| id.as_raw() != session as i32)?;
    let handle = watch_pid(id).ok()?;
    // Job control may have changed while we obtained the handle. Retain only
    // the handle, never the number, for both hangup and escalation.
    (foreground_group(master, session) == Some(id) && nix::unistd::getpgid(Some(id)) == Ok(id))
        .then_some(handle)
}

#[cfg(target_os = "linux")]
pub(super) fn signal_job(handle: &OwnedFd, signal: Signal) {
    use rustix::process::{Signal as ProcessSignal, pidfd_send_signal};
    if signal_group(handle, signal)
        .is_err_and(|error| error.kind() == crate::ErrorKind::Unsupported)
    {
        // An older kernel can still address the original leader safely.
        let signal = ProcessSignal::from_named_raw(signal as i32).expect("named POSIX signal");
        let _ = pidfd_send_signal(handle, signal);
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn signal_group(handle: &OwnedFd, signal: Signal) -> crate::Result<()> {
    use std::os::fd::AsRawFd;
    // rustix 1.1 only exposes flags=0. Linux 6.9+ can address the original
    // group through its pidfd, even after the leader exits.
    // SAFETY: the descriptor stays owned during the call. Null requests the
    // kernel's default siginfo; no userspace buffer is accessed.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            handle.as_raw_fd(),
            signal as libc::c_int,
            std::ptr::null::<libc::siginfo_t>(),
            libc::PIDFD_SIGNAL_PROCESS_GROUP,
        )
    };
    if result == 0 || Errno::last() == Errno::ESRCH {
        return Ok(());
    }
    if Errno::last() == Errno::EINVAL {
        return Err(crate::Error::new(
            crate::ErrorKind::Unsupported,
            "process-group shutdown requires Linux 6.9 pidfd group signaling",
        ));
    }
    Err(std::io::Error::last_os_error().into())
}

#[cfg(target_os = "linux")]
pub(crate) fn signal_leader(handle: &OwnedFd, signal: Signal) -> crate::Result<()> {
    use rustix::{
        io::Errno,
        process::{Signal as ProcessSignal, pidfd_send_signal},
    };
    let signal = ProcessSignal::from_named_raw(signal as i32).expect("named POSIX signal");
    match pidfd_send_signal(handle, signal) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(std::io::Error::from(error).into()),
    }
}

fn wait_until(monitor: &OwnedFd, deadline: Instant) {
    let mut fds = [PollFd::new(monitor.as_fd(), PollFlags::POLLIN)];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        // Round up to poll's precision. GRACE bounds this to 500 ms.
        let ms = remaining.as_nanos().div_ceil(1_000_000) as u16;
        if poll(&mut fds, ms) != Err(Errno::EINTR) {
            return;
        }
    }
}

pub(super) struct Shutdown {
    shell: Pid,
    #[cfg(target_os = "linux")]
    job: Option<OwnedFd>,
    deadline: Instant,
}

impl Shutdown {
    pub(super) fn new(pid: u32, master: &File) -> Self {
        let shell = Pid::from_raw(pid as i32);
        #[cfg(target_os = "linux")]
        let job = foreground(master, pid);
        // kqueue observes exit but cannot target signals. On macOS let the
        // kernel hang up the foreground job when its controlling shell exits.
        #[cfg(target_os = "macos")]
        let _ = master;
        let deadline = Instant::now() + GRACE;
        #[cfg(target_os = "linux")]
        if let Some(job) = &job {
            signal_job(job, Signal::SIGHUP);
        }
        let _ = killpg(shell, Signal::SIGHUP);
        Self {
            shell,
            #[cfg(target_os = "linux")]
            job,
            deadline,
        }
    }

    #[cfg(feature = "shared-io")]
    pub(super) fn has_foreground_job(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.job.is_some()
        }
        #[cfg(target_os = "macos")]
        {
            false
        }
    }

    pub(super) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(super) fn kill(&self) {
        #[cfg(target_os = "linux")]
        if let Some(job) = &self.job {
            signal_job(job, Signal::SIGKILL);
        }
        // Finish the shell's group before its owner reaps the direct child.
        let _ = killpg(self.shell, Signal::SIGKILL);
    }
}

pub(super) fn terminate(pid: u32, master: &File, monitor: &OwnedFd) {
    let shutdown = Shutdown::new(pid, master);
    // Both watches are armed before hangup. An early shell exit cannot cancel
    // the job's grace period, and an unresponsive job cannot extend it.
    wait_until(monitor, shutdown.deadline());
    #[cfg(target_os = "linux")]
    if let Some(job) = &shutdown.job {
        wait_until(job, shutdown.deadline());
    }
    shutdown.kill();
}
