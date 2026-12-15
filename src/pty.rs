use crate::ForegroundProcess;
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::{signal::Signal, wait::waitpid},
    unistd::{Pid, setsid},
};
use std::{
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    thread,
};

pub(crate) mod input;
mod lifecycle;
mod notification;
mod output;
pub use input::Input;
use lifecycle::{foreground_group, signal_session};
use notification::Notification;

pub struct Pty {
    pub input: Input,
    output: output::Output,
    pub exit: Arc<AtomicI32>,
    pub stop: Arc<AtomicBool>,
    pub pid: u32,
    master: Rc<File>,
    io_worker: Option<thread::JoinHandle<()>>,
    supervisor: Option<thread::JoinHandle<()>>,
    shutdown: Arc<Notification>,
    _resources: Option<crate::shell::Resources>,
}

/// Own the descriptor used by synchronous report callbacks, never a borrowed fd.
pub(crate) struct ResumeSource {
    master: Rc<File>,
    pid: u32,
    exit: Arc<AtomicI32>,
}

impl ResumeSource {
    pub fn report(&self, handler: &mut dyn crate::ResumeHandler, osc: u16, body: &[u8]) {
        if self.exit.load(Ordering::Acquire) != -1 {
            return;
        }
        let foreground =
            foreground_group(&self.master, self.pid).map(|group| group.as_raw() as u32);
        handler.report(self.pid, foreground, osc, body);
    }
}

impl Pty {
    pub fn spawn(
        shell: &str,
        cwd: Option<&Path>,
        size: crate::PtySize,
        shell_integration: bool,
        token: Option<&str>,
    ) -> io::Result<Self> {
        let mut command = Command::new(shell);
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let basename = Path::new(shell)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        command.arg0(format!("-{basename}"));
        Self::spawn_command(command, size, Some((shell, shell_integration)), token, None)
    }

    /// Launch the supplied program literally, without login arguments or shell integration.
    pub(crate) fn command(command: Command, size: crate::PtySize) -> io::Result<Self> {
        Self::spawn_command(command, size, None, None, None)
    }

    #[cfg(target_os = "linux")]
    pub fn resume(
        program: crate::ResumeProgram,
        size: crate::PtySize,
        token: Option<&str>,
    ) -> io::Result<Self> {
        let Some(arg0) = program.argv.first() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "resume argv must contain arg0",
            ));
        };
        if !program.cwd.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "resume cwd must be absolute",
            ));
        }
        // The actual executable is the pinned file; this path is never executed.
        let mut command = Command::new("/proc/self/exe");
        command
            .arg0(arg0)
            .args(&program.argv[1..])
            .current_dir(&program.cwd);
        Self::spawn_command(command, size, None, token, Some(program))
    }

    #[cfg(not(target_os = "linux"))]
    pub fn resume(
        _program: crate::ResumeProgram,
        _size: crate::PtySize,
        _token: Option<&str>,
    ) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "pinned executable resume requires Linux execveat",
        ))
    }

    fn spawn_command(
        mut command: Command,
        size: crate::PtySize,
        shell: Option<(&str, bool)>,
        token: Option<&str>,
        program: Option<crate::ResumeProgram>,
    ) -> io::Result<Self> {
        let size = nix::pty::Winsize {
            ws_row: size.rows,
            ws_col: size.columns,
            ws_xpixel: size.width,
            ws_ypixel: size.height,
        };
        let pair = nix::pty::openpty(Some(&size), None)?;
        let master = File::from(pair.master);
        let slave = File::from(pair.slave);
        for fd in [&master, &slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        }
        command
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave))
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "terminal-engine")
            .env_remove("OSC7577_TOKEN");
        if let Some(token) = token {
            command.env("OSC7577_TOKEN", token);
        }
        // Keep user locale categories intact; only supply an absent LANG.
        if std::env::var_os("LANG").is_none() {
            command.env("LANG", "C.UTF-8");
        }
        let resources = shell
            .map(|(shell, integration)| crate::shell::configure(&mut command, shell, integration))
            .transpose()?
            .flatten();
        #[cfg(target_os = "linux")]
        let direct = program
            .map(|program| lifecycle::DirectExec::new(program, &command))
            .transpose()?;
        #[cfg(not(target_os = "linux"))]
        if program.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "pinned executable resume requires Linux execveat",
            ));
        }
        unsafe {
            command.pre_exec(move || {
                setsid()?;
                rustix::process::ioctl_tiocsctty(BorrowedFd::borrow_raw(libc::STDIN_FILENO))?;
                #[cfg(target_os = "linux")]
                if let Some(direct) = &direct {
                    return Err(direct.exec());
                }
                Ok(())
            });
        }
        let flags = OFlag::from_bits_truncate(fcntl(&master, FcntlArg::F_GETFL)?);
        fcntl(&master, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        let io_master = master.try_clone()?;
        let monitor_master = master.try_clone()?;
        let (input, writes) = input::channel()?;
        let output = output::Output::new()?;
        let shutdown = Arc::new(Notification::new()?);
        let mut child = command.spawn()?;
        let pid = child.id();
        // Command retains its configured Stdio descriptors after spawn. Close
        // them now, or the parent's slave references would prevent PTY EOF.
        drop(command);
        let monitor = match lifecycle::exit_monitor(&mut child) {
            Ok(monitor) => monitor,
            Err(error) => {
                if matches!(child.try_wait(), Ok(None)) {
                    signal_session(pid, &monitor_master, Signal::SIGKILL);
                    let _ = child.wait();
                }
                return Err(error);
            }
        };
        // A failed kqueue registration can already have reaped a short-lived
        // child. Never use its numeric group ID during startup rollback.
        let unreaped = monitor.is_some();
        let stop = Arc::new(AtomicBool::new(false));
        let exit = Arc::new(AtomicI32::new(-1));
        let io_stop = stop.clone();
        let reads = output.clone();
        let io_worker = match thread::Builder::new()
            .name("terminal-engine-pty-io".into())
            .spawn(move || io_loop(io_master, writes, reads, io_stop))
        {
            Ok(worker) => worker,
            Err(error) => {
                if unreaped {
                    signal_session(pid, &monitor_master, Signal::SIGKILL);
                    let _ = child.wait();
                }
                return Err(error);
            }
        };
        let child_exit = exit.clone();
        let child_shutdown = shutdown.clone();
        let child_output = output.clone();
        let supervisor = thread::Builder::new()
            .name("terminal-engine-pty-supervisor".into())
            .spawn(move || {
                lifecycle::supervise(
                    child,
                    monitor,
                    monitor_master,
                    child_shutdown,
                    child_exit,
                    child_output,
                );
            });
        let supervisor = match supervisor {
            Ok(worker) => worker,
            Err(error) => {
                stop.store(true, Ordering::Release);
                input.close();
                if !unreaped {
                    let _ = io_worker.join();
                    return Err(error);
                }
                signal_session(pid, &master, Signal::SIGKILL);
                let _ = io_worker.join();
                // Failed thread creation drops its closure and Child without reaping.
                loop {
                    match waitpid(Pid::from_raw(pid as i32), None) {
                        Err(Errno::EINTR) => continue,
                        _ => break,
                    }
                }
                return Err(error);
            }
        };
        Ok(Self {
            input,
            output,
            exit,
            stop,
            pid,
            master: Rc::new(master),
            shutdown,
            io_worker: Some(io_worker),
            supervisor: Some(supervisor),
            _resources: resources,
        })
    }

    pub(super) fn resume_source(&self) -> ResumeSource {
        ResumeSource {
            master: self.master.clone(),
            pid: self.pid,
            exit: self.exit.clone(),
        }
    }

    /// Observe only on request. Do not read command arguments or the environment.
    pub(super) fn foreground(&self) -> Option<ForegroundProcess> {
        if self.exit.load(Ordering::Acquire) != -1 {
            return None;
        }
        let group = foreground_group(&self.master, self.pid)?;
        let basename = foreground_name(group.as_raw())?;
        // A group leader can disappear, or the shell can reclaim the PTY during lookup.
        if foreground_group(&self.master, self.pid)? != group {
            return None;
        }
        let name = crate::display_text(basename.as_bytes());
        // Do not turn a disguised executable into another program's apparent name.
        if name != basename {
            return None;
        }
        Some(ForegroundProcess {
            process_group: group.as_raw() as u32,
            name,
        })
    }

    pub fn check_error(&self) -> crate::Result<()> {
        self.input.check_error()
    }
    pub(super) fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.output.set_waker(waker);
    }
    pub(super) fn begin_output(&self) -> usize {
        self.output.begin_service()
    }
    pub(super) fn output_bytes(&self) -> usize {
        self.output.bytes()
    }
    pub(super) fn output_stats(&self) -> crate::session::resources::OutputBufferStats {
        self.output.stats()
    }
    pub(super) fn set_output_max_bytes(&self, max: Option<std::num::NonZeroUsize>) {
        self.output.set_max_bytes(max);
    }
    pub(super) fn output_max_bytes(&self) -> Option<std::num::NonZeroUsize> {
        self.output.max_bytes()
    }
    pub(super) fn take_output(&self) -> Option<(Vec<u8>, usize)> {
        self.output.take()
    }
    pub(super) fn recycle_output(&self, bytes: Vec<u8>) {
        self.output.recycle(bytes);
    }
    pub(super) fn output_drained(&self) -> bool {
        self.output.finished()
    }
    pub(super) fn wake(&self) {
        self.output.wake();
    }

    pub fn resize(&self, columns: u16, rows: u16, width: u16, height: u16) -> io::Result<()> {
        rustix::termios::tcsetwinsize(
            self.master.as_ref(),
            rustix::termios::Winsize {
                ws_row: rows,
                ws_col: columns,
                ws_xpixel: width,
                ws_ypixel: height,
            },
        )?;
        Ok(())
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.input.close();
        self.shutdown.notify();
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
        if let Some(io_worker) = self.io_worker.take() {
            let _ = io_worker.join();
        }
    }
}

#[cfg(target_os = "linux")]
fn foreground_name(group: i32) -> Option<String> {
    let executable = std::fs::read_link(format!("/proc/{group}/exe")).ok()?;
    Some(executable.file_name()?.to_str()?.to_owned())
}

#[cfg(target_os = "macos")]
fn foreground_name(group: i32) -> Option<String> {
    let executable = libproc::libproc::proc_pid::pidpath(group).ok()?;
    Some(Path::new(&executable).file_name()?.to_str()?.to_owned())
}

fn io_loop(
    mut master: File,
    mut writes: input::Consumer,
    reads: output::Output,
    stop: Arc<AtomicBool>,
) {
    let mut pending_write: Option<Vec<u8>> = None;
    let mut write_offset = 0;
    while !stop.load(Ordering::Acquire) {
        if pending_write.is_none() {
            match writes.next_chunk() {
                Ok(Some(bytes)) => {
                    pending_write = Some(bytes);
                    write_offset = 0;
                }
                Ok(None) => {}
                Err(error) => {
                    writes.fail(error);
                    break;
                }
            }
        }
        let events = if reads.can_read() {
            PollFlags::POLLIN
        } else {
            PollFlags::empty()
        } | if pending_write.is_some() {
            PollFlags::POLLOUT
        } else {
            PollFlags::empty()
        };
        let ready = {
            let mut fds = [
                PollFd::new(writes.as_fd(), PollFlags::POLLIN),
                PollFd::new(reads.as_fd(), PollFlags::POLLIN),
                PollFd::new(master.as_fd(), events),
            ];
            // Exclude a full read-only PTY, otherwise POLLHUP can spin while
            // queued output waits for the owner to return capacity.
            let count = if events.is_empty() { 2 } else { 3 };
            match poll(&mut fds[..count], PollTimeout::NONE) {
                Ok(_) => {}
                Err(Errno::EINTR) => continue,
                Err(error) => {
                    writes.fail(error.into());
                    break;
                }
            }
            [fds[0].revents(), fds[1].revents(), fds[2].revents()]
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        let failures = PollFlags::POLLERR | PollFlags::POLLHUP | PollFlags::POLLNVAL;
        if ready[0].is_none_or(|events| events.intersects(failures))
            || ready[1].is_none_or(|events| events.intersects(failures))
        {
            writes.fail(io::Error::other("PTY notification descriptor failed"));
            break;
        }
        if ready[0].is_some_and(|events| events.contains(PollFlags::POLLIN)) {
            if let Err(error) = writes.drain_notification() {
                writes.fail(error);
                break;
            }
        }
        if ready[1].is_some_and(|events| events.contains(PollFlags::POLLIN)) {
            if let Err(error) = reads.drain_notification() {
                writes.fail(error);
                break;
            }
        }
        let Some(master_events) = ready[2] else {
            writes.fail(io::Error::other("PTY descriptor reported unknown events"));
            break;
        };
        if master_events.contains(PollFlags::POLLNVAL) {
            writes.fail(io::Error::other("PTY descriptor is invalid"));
            break;
        }
        if master_events.contains(PollFlags::POLLOUT) {
            if let Some(bytes) = pending_write.as_ref() {
                match master.write(&bytes[write_offset..]) {
                    Ok(0) => {
                        writes.fail(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "PTY write returned zero",
                        ));
                        break;
                    }
                    Ok(count) => {
                        write_offset += count;
                        if write_offset == bytes.len() {
                            writes.recycle(pending_write.take().unwrap());
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                        pending_write = None;
                    }
                    Err(error) => {
                        writes.fail(error);
                        break;
                    }
                }
            }
        }
        let mut eof = false;
        if master_events.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR) {
            match reads.read(&mut master) {
                Ok(Some(0)) => eof = true,
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    if error.raw_os_error() != Some(libc::EIO) {
                        writes.fail(error);
                    }
                    eof = true;
                }
            }
        }
        if eof {
            break;
        }
    }
    // Publish input closure before the output-finished callback can run.
    drop(writes);
    reads.finish();
}

pub fn validate_shell(shell: &str) -> Result<(), String> {
    if shell.as_bytes().contains(&0) {
        return Err("shell path contains NUL".into());
    }
    if !Path::new(shell).is_absolute() {
        return Err("shell path must be absolute".into());
    }
    Ok(())
}
