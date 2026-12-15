use super::output::{Notification, Output};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::signal::{Signal, killpg},
    unistd::{Pid, getsid, tcgetpgrp},
};
use std::{
    fs::File,
    io,
    os::fd::{AsFd, OwnedFd},
    process::Child,
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) fn foreground_group(master: &File, pid: u32) -> Option<Pid> {
    let group = tcgetpgrp(master).ok()?;
    (group.as_raw() > 0
        && getsid(Some(group)).ok()?.as_raw() == pid as i32
        && tcgetpgrp(master).ok()? == group)
        .then_some(group)
}

pub(super) fn signal_session(pid: u32, master: &File, signal: Signal) {
    if let Some(group) = foreground_group(master, pid).filter(|group| group.as_raw() != pid as i32)
    {
        let _ = killpg(group, signal);
    }
    let _ = killpg(Pid::from_raw(pid as i32), signal);
}

/// An owned, readiness-driven exit source, independent of PTY output capacity.
#[cfg(target_os = "linux")]
pub(super) fn exit_monitor(child: &mut Child) -> io::Result<Option<OwnedFd>> {
    use rustix::process::{Pid, PidfdFlags, pidfd_open};
    let pid = Pid::from_raw(child.id() as i32).expect("child has a positive process ID");
    Ok(Some(pidfd_open(pid, PidfdFlags::empty())?))
}

#[cfg(target_os = "macos")]
pub(super) fn exit_monitor(child: &mut Child) -> io::Result<Option<OwnedFd>> {
    use nix::{
        fcntl::{FcntlArg, FdFlag, fcntl},
        sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue},
    };
    let queue = Kqueue::new()?;
    fcntl(&queue, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    let event = KEvent::new(
        child.id() as usize,
        EventFilter::EVFILT_PROC,
        EvFlags::EV_ADD | EvFlags::EV_ONESHOT,
        FilterFlag::NOTE_EXIT,
        0,
        0,
    );
    loop {
        match queue.kevent(&[event], &mut [], None) {
            Ok(_) => return Ok(Some(queue.into())),
            Err(Errno::EINTR) => continue,
            // A very short-lived child can exit before registration. try_wait
            // reaps it and caches its status for the supervisor's wait call.
            Err(Errno::ESRCH) if child.try_wait()?.is_some() => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
}

pub(super) fn supervise(
    mut child: Child,
    monitor: Option<OwnedFd>,
    master: File,
    shutdown: Arc<Notification>,
    exit: Arc<AtomicI32>,
    output: Output,
) {
    let pid = child.id();
    if let Some(monitor) = monitor {
        let mut closing: Option<Instant> = None;
        loop {
            let mut fds = [
                PollFd::new(monitor.as_fd(), PollFlags::POLLIN),
                PollFd::new(shutdown.as_fd(), PollFlags::POLLIN),
            ];
            // Shutdown has one grace deadline, not an interval or exit poll.
            let timeout = closing.map_or(PollTimeout::NONE, |due| {
                PollTimeout::try_from(
                    due.saturating_duration_since(Instant::now())
                        .as_millis()
                        .saturating_add(1)
                        .min(i32::MAX as u128) as i32,
                )
                .unwrap()
            });
            let count = if closing.is_some() { 1 } else { 2 };
            let result = poll(&mut fds[..count], timeout);
            if matches!(result, Err(Errno::EINTR)) {
                continue;
            }
            if fds[0]
                .revents()
                .is_some_and(|events| events.intersects(PollFlags::POLLIN | PollFlags::POLLHUP))
            {
                break;
            }
            if result.is_err()
                || closing.is_some()
                || fds[0].revents().is_none_or(|events| {
                    events.intersects(PollFlags::POLLERR | PollFlags::POLLNVAL)
                })
            {
                signal_session(pid, &master, Signal::SIGKILL);
                break;
            }
            if fds[1].revents().is_none_or(|events| !events.is_empty()) {
                signal_session(pid, &master, Signal::SIGHUP);
                closing = Some(Instant::now() + Duration::from_millis(500));
            }
        }
    }
    use std::os::unix::process::ExitStatusExt;
    let code = child
        .wait()
        .map(|status| {
            status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
        })
        .unwrap_or(255);
    exit.store(code, Ordering::Release);
    output.wake();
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

    pub(in crate::pty) struct DirectExec {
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
        pub(in crate::pty) fn new(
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

        pub(in crate::pty) fn exec(&self) -> io::Error {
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
