mod shutdown;
#[cfg(all(test, target_os = "linux"))]
mod tests;

use super::{Notification, output::Output};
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
};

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
        // A short-lived child can exit before kqueue registration. try_wait
        // reaps it and caches its status for the supervisor's wait call.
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
    monitor: Option<OwnedFd>,
    master: File,
    shutdown: Arc<Notification>,
    exit: Arc<AtomicI32>,
    output: Output,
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
                    shutdown::terminate(pid, &master, monitor);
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
