#[cfg(all(test, target_os = "macos"))]
mod macos_tests;
pub(super) mod shutdown;
#[cfg(all(test, target_os = "linux"))]
mod tests;

use super::{Notification, output::Output};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::signal::{Signal, killpg},
    unistd::{Pid, getsid, tcgetpgrp},
};
#[cfg(feature = "shared-io")]
use std::os::fd::BorrowedFd;
use std::{
    fs::File,
    io,
    os::fd::{AsFd, OwnedFd},
    process::Child,
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
};
use web_time::Instant;

pub(super) fn foreground_group(master: &File, pid: u32) -> Option<Pid> {
    let group = tcgetpgrp(master).ok()?;
    (group.as_raw() > 0
        && getsid(Some(group)).ok()?.as_raw() == pid as i32
        && tcgetpgrp(master).ok()? == group)
        .then_some(group)
}

pub(super) fn signal_session(pid: u32, master: &File, signal: Signal) {
    #[cfg(target_os = "linux")]
    if let Some(job) = shutdown::foreground(master, pid) {
        shutdown::signal_job(&job, signal);
    }
    #[cfg(target_os = "macos")]
    let _ = master;
    let _ = killpg(Pid::from_raw(pid as i32), signal);
}

/// An owned, readiness-driven exit source, independent of PTY output capacity.
pub(super) fn exit_monitor(child: &mut Child) -> io::Result<Option<OwnedFd>> {
    let pid = Pid::from_raw(child.id() as i32);
    match watch_pid(pid) {
        Ok(monitor) => Ok(Some(monitor)),
        // XNU hides the PID before ttywait drains the slave. Only a
        // supervisor running alongside the reader can safely wait here.
        #[cfg(target_os = "macos")]
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(None),
        #[cfg(target_os = "linux")]
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) && child.try_wait()?.is_some() => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[cfg(target_os = "linux")]
fn watch_pid(pid: Pid) -> io::Result<OwnedFd> {
    use rustix::process::{Pid, PidfdFlags, pidfd_open};
    let pid = Pid::from_raw(pid.as_raw()).expect("positive process ID");
    Ok(pidfd_open(pid, PidfdFlags::empty())?)
}

#[cfg(target_os = "macos")]
fn watch_pid(pid: Pid) -> io::Result<OwnedFd> {
    use nix::{
        fcntl::{FcntlArg, FdFlag, fcntl},
        sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue},
    };
    let queue = Kqueue::new()?;
    fcntl(&queue, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    let event = KEvent::new(
        pid.as_raw() as usize,
        EventFilter::EVFILT_PROC,
        EvFlags::EV_ADD | EvFlags::EV_ONESHOT,
        FilterFlag::NOTE_EXIT,
        0,
        0,
    );
    loop {
        match queue.kevent(&[event], &mut [], None) {
            Ok(_) => return Ok(queue.into()),
            Err(Errno::EINTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

pub(super) fn supervise(
    mut child: Child,
    monitor: Option<Arc<OwnedFd>>,
    master: Arc<File>,
    shutdown: Arc<Notification>,
    exit: Arc<AtomicI32>,
    output: Output,
    process_gate: Arc<std::sync::Mutex<bool>>,
) {
    let pid = child.id();
    if let Some(monitor) = monitor {
        let mut fds = [
            PollFd::new(monitor.as_fd(), PollFlags::POLLIN),
            PollFd::new(shutdown.as_fd(), PollFlags::POLLIN),
        ];
        loop {
            match poll(&mut fds, PollTimeout::NONE) {
                Err(Errno::EINTR) => continue,
                Ok(_)
                    if fds[1]
                        .revents()
                        .is_some_and(|flags| flags.contains(PollFlags::POLLIN)) =>
                {
                    shutdown::terminate(pid, &master, &monitor);
                }
                Ok(_)
                    if fds[0].revents().is_some_and(|flags| {
                        flags.intersects(PollFlags::POLLIN | PollFlags::POLLHUP)
                    }) => {}
                _ => signal_session(pid, &master, Signal::SIGKILL),
            }
            break;
        }
    }
    // Darwin can defer wait completion until the reader drains the slave.
    // Disable numeric signaling before reaping, but never hold the owner lock
    // across that wait: shutdown must remain bounded while output is queued.
    *process_gate.lock().unwrap() = true;
    let termination = crate::termination::ProcessTermination::from_wait(child.wait());
    exit.store(termination.encode(), Ordering::Release);
    output.wake();
}

#[cfg(feature = "shared-io")]
enum Phase {
    Running,
    Grace(shutdown::Shutdown),
    Killing,
    Reaped,
}

/// A child whose exit and bounded shutdown can share an external poll loop.
#[cfg(feature = "shared-io")]
pub(super) struct Process {
    child: Child,
    monitor: Option<Arc<OwnedFd>>,
    master: Arc<File>,
    shutdown: Arc<Notification>,
    exit: Arc<AtomicI32>,
    output: Output,
    phase: Phase,
    process_gate: Arc<std::sync::Mutex<bool>>,
}

#[cfg(feature = "shared-io")]
impl Process {
    pub(super) fn new(
        child: Child,
        monitor: Option<Arc<OwnedFd>>,
        master: Arc<File>,
        shutdown: Arc<Notification>,
        exit: Arc<AtomicI32>,
        output: Output,
        process_gate: Arc<std::sync::Mutex<bool>>,
    ) -> Self {
        Self {
            child,
            monitor,
            master,
            shutdown,
            exit,
            output,
            process_gate,
            phase: Phase::Running,
        }
    }

    pub(super) fn shutdown_fd(&self) -> BorrowedFd<'_> {
        self.shutdown.as_fd()
    }

    pub(super) fn monitor_fd(&self) -> Option<BorrowedFd<'_>> {
        match &self.phase {
            Phase::Running | Phase::Killing => self.monitor.as_ref().map(AsFd::as_fd),
            Phase::Grace(shutdown) if !shutdown.has_foreground_job() => {
                self.monitor.as_ref().map(AsFd::as_fd)
            }
            // A shell may exit before its foreground job. Do not spin on its
            // ready descriptor or reap its reserved group ID during grace.
            Phase::Grace(_) | Phase::Reaped => None,
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match &self.phase {
            Phase::Grace(shutdown) => Some(shutdown.deadline()),
            _ => None,
        }
    }

    pub(super) fn advance(&mut self, shutdown: bool, exited: bool) -> bool {
        if matches!(self.phase, Phase::Reaped) {
            return true;
        }
        if shutdown {
            let _ = self.shutdown.drain();
            // No monitor means exit_monitor already reaped and cached status.
            // Its numeric process group is no longer reserved for us.
            if matches!(self.phase, Phase::Running) && self.monitor.is_some() {
                self.phase = Phase::Grace(shutdown::Shutdown::new(self.child.id(), &self.master));
            }
        }
        if let Phase::Grace(shutdown) = &self.phase {
            if (!exited || shutdown.has_foreground_job()) && Instant::now() < shutdown.deadline() {
                return false;
            }
            shutdown.kill();
            self.phase = Phase::Killing;
        }
        if matches!(self.phase, Phase::Running) && self.monitor.is_some() && !exited {
            return false;
        }
        let gate = self.process_gate.clone();
        let _guard = gate.lock().unwrap();
        loop {
            match self.child.try_wait() {
                Ok(None) => return false,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Ok(Some(status)) => self.finish(Ok(status)),
                Err(error) => self.finish(Err(error)),
            }
            return true;
        }
    }

    fn finish(&mut self, status: io::Result<std::process::ExitStatus>) {
        self.phase = Phase::Reaped;
        let termination = crate::termination::ProcessTermination::from_wait(status);
        self.exit.store(termination.encode(), Ordering::Release);
        self.output.wake();
    }
}

#[cfg(feature = "shared-io")]
impl Drop for Process {
    fn drop(&mut self) {
        if matches!(self.phase, Phase::Reaped) {
            return;
        }
        // Launch failures can drop this owner before a poll loop accepts it.
        // Kill before waiting, while the unreaped child still reserves its ID.
        if self.monitor.is_some() {
            match &self.phase {
                Phase::Grace(shutdown) => shutdown.kill(),
                Phase::Running => {
                    signal_session(self.child.id(), &self.master, Signal::SIGKILL);
                }
                Phase::Killing | Phase::Reaped => {}
            }
        }
        *self.process_gate.lock().unwrap() = true;
        let status = self.child.wait();
        self.finish(status);
    }
}

#[cfg(target_os = "linux")]
mod pinned {
    use std::{
        collections::BTreeMap,
        ffi::CString,
        fs::File,
        io,
        os::{fd::AsRawFd, unix::ffi::OsStrExt},
        process::Command,
    };

    pub(in crate::transport::pty) struct DirectExec {
        executable: File,
        _argv: Vec<CString>,
        _env: Vec<CString>,
        argv: Vec<*const libc::c_char>,
        env: Vec<*const libc::c_char>,
    }

    // Pointers refer only to immutable CString allocations owned by this value.
    unsafe impl Send for DirectExec {}
    unsafe impl Sync for DirectExec {}

    impl DirectExec {
        pub(in crate::transport::pty) fn new(
            program: crate::ResumeProgram,
            command: &Command,
        ) -> io::Result<Self> {
            let invalid = || {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "resume arguments or environment contain NUL",
                )
            };
            let argv = program
                .argv
                .into_iter()
                .map(|arg| CString::new(arg).map_err(|_| invalid()))
                .collect::<io::Result<Vec<_>>>()?;
            let mut environment: BTreeMap<_, _> = std::env::vars_os().collect();
            for (key, value) in command.get_envs() {
                if let Some(value) = value {
                    environment.insert(key.to_owned(), value.to_owned());
                } else {
                    environment.remove(key);
                }
            }
            let env = environment
                .into_iter()
                .map(|(key, value)| {
                    let mut entry = key.into_encoded_bytes();
                    entry.push(b'=');
                    entry.extend_from_slice(value.as_bytes());
                    CString::new(entry).map_err(|_| invalid())
                })
                .collect::<io::Result<Vec<_>>>()?;
            let argv_ptrs = argv
                .iter()
                .map(|arg| arg.as_ptr())
                .chain(std::iter::once(std::ptr::null()))
                .collect();
            let env_ptrs = env
                .iter()
                .map(|entry| entry.as_ptr())
                .chain(std::iter::once(std::ptr::null()))
                .collect();
            Ok(Self {
                executable: program.executable,
                _argv: argv,
                _env: env,
                argv: argv_ptrs,
                env: env_ptrs,
            })
        }

        pub(in crate::transport::pty) fn exec(&self) -> io::Error {
            // nix::execveat allocates argument arrays after fork. Prepare them
            // before fork instead. No PATH lookup or ENOEXEC shell fallback.
            unsafe {
                libc::syscall(
                    libc::SYS_execveat,
                    self.executable.as_raw_fd(),
                    c"".as_ptr(),
                    self.argv.as_ptr(),
                    self.env.as_ptr(),
                    libc::AT_EMPTY_PATH,
                );
            }
            io::Error::last_os_error()
        }
    }
}
#[cfg(target_os = "linux")]
pub(super) use pinned::DirectExec;
