use crate::ForegroundProcess;
use std::{
    fs::File,
    io::Result as IoResult,
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    thread,
};

#[cfg(feature = "shared-io")]
mod group;
pub(crate) mod input;
mod io;
mod lifecycle;
mod notification;
mod output;
pub(crate) mod shell;
mod shutdown;
mod spawn;
mod worker;
pub use input::Input;
use lifecycle::foreground_group;
use notification::Notification;
pub(crate) use shutdown::Shutdown;

enum Worker {
    Thread(thread::JoinHandle<()>),
    #[cfg(feature = "shared-io")]
    Group(group::Handle),
}

impl Worker {
    fn join(self) {
        match self {
            Self::Thread(worker) => {
                let _ = worker.join();
            }
            #[cfg(feature = "shared-io")]
            Self::Group(worker) => worker.join(),
        }
    }
}

pub struct Pty {
    pub input: Input,
    output: output::Output,
    pub exit: Arc<AtomicI32>,
    pub stop: Arc<AtomicBool>,
    pub pid: u32,
    master: Arc<File>,
    io_worker: Option<Worker>,
    supervisor: Option<thread::JoinHandle<()>>,
    shutdown: Arc<Notification>,
    process_gate: Arc<Mutex<bool>>,
    #[cfg(target_os = "linux")]
    group_handle: Option<Arc<std::os::fd::OwnedFd>>,
    _resources: Option<shell::Resources>,
}

/// Own the descriptor used by synchronous report callbacks, never a borrowed fd.
pub(crate) struct ResumeSource {
    master: Arc<File>,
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
    pub(crate) fn worker_kind(&self) -> Option<crate::WorkerKind> {
        Some(match self.io_worker.as_ref()? {
            Worker::Thread(_) => crate::WorkerKind::Dedicated,
            #[cfg(feature = "shared-io")]
            Worker::Group(_) => crate::WorkerKind::Shared,
        })
    }

    pub fn spawn(
        shell: &str,
        cwd: Option<&Path>,
        size: crate::PtySize,
        shell_integration: bool,
        token: Option<&str>,
        identity: &crate::TerminalIdentity,
    ) -> IoResult<Self> {
        spawn::spawn(shell, cwd, size, shell_integration, token, identity)
    }

    /// Launch the supplied program literally, without login arguments or shell integration.
    pub(crate) fn command(
        command: Command,
        size: crate::PtySize,
        identity: &crate::TerminalIdentity,
    ) -> IoResult<Self> {
        spawn::command(command, size, identity)
    }

    #[cfg(target_os = "linux")]
    pub fn resume(
        program: crate::ResumeProgram,
        size: crate::PtySize,
        token: Option<&str>,
        identity: &crate::TerminalIdentity,
    ) -> IoResult<Self> {
        spawn::resume(program, size, token, identity)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn resume(
        _program: crate::ResumeProgram,
        _size: crate::PtySize,
        _token: Option<&str>,
        identity: &crate::TerminalIdentity,
    ) -> IoResult<Self> {
        spawn::resume(_program, _size, _token, identity)
    }

    pub(crate) fn resume_source(&self) -> ResumeSource {
        ResumeSource {
            master: self.master.clone(),
            pid: self.pid,
            exit: self.exit.clone(),
        }
    }

    /// Observe only on request. Do not read command arguments or the environment.
    pub(crate) fn foreground(&self) -> Option<ForegroundProcess> {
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
        match self.input.check_error() {
            // A closed write half must not suspend parsing the independent read half.
            Err(error)
                if self.input.is_closed()
                    && error.kind() == crate::ErrorKind::Io(std::io::ErrorKind::BrokenPipe) =>
            {
                Ok(())
            }
            result => result,
        }
    }
    pub(crate) fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.input.set_waker(waker.clone());
        self.output.set_waker(waker);
    }
    pub(crate) fn begin_output(&self) -> usize {
        self.output.begin_service()
    }
    pub(crate) fn output_bytes(&self) -> usize {
        self.output.bytes()
    }
    pub(crate) fn output_stats(&self) -> crate::session::resources::OutputBufferStats {
        self.output.stats()
    }
    pub(crate) fn set_output_max_bytes(&self, max: Option<std::num::NonZeroUsize>) {
        self.output.set_max_bytes(max);
    }
    pub(crate) fn output_max_bytes(&self) -> Option<std::num::NonZeroUsize> {
        self.output.max_bytes()
    }
    pub(crate) fn take_output(&self) -> Option<output::Chunk> {
        self.output.take()
    }
    pub(crate) fn recycle_output(&self, chunk: output::Chunk) {
        self.output.recycle(chunk);
    }
    pub(crate) fn output_drained(&self) -> bool {
        self.output.finished()
    }
    pub(crate) fn take_delivery(&self, enabled: bool) -> u64 {
        self.output.take_delivery(enabled)
    }
    pub(crate) fn wake(&self) {
        self.output.wake();
    }

    pub(crate) fn set_transport_limits(&self, limits: crate::TransportLimits) {
        self.input.set_limits(limits);
        self.output.set_transport_limits(limits);
    }

    pub(crate) fn set_transport_budget(&self, budget: crate::TransportBudget) -> IoResult<()> {
        let old = self
            .input
            .set_budget_with(budget.clone(), || self.output.set_budget(budget))?;
        if let Some(old) = old {
            old.notify();
        }
        Ok(())
    }

    pub(crate) fn transport_diagnostics(&self) -> crate::TransportDiagnostics {
        let mut diagnostics = self.input.diagnostics();
        diagnostics.usage.output_bytes = self.output.bytes() as u64;
        diagnostics.received_output_bytes = self.output.received_bytes();
        diagnostics.applied_output_bytes = self.output.applied_bytes();
        diagnostics
    }

    pub(crate) fn received_output_bytes(&self) -> u64 {
        self.output.received_bytes()
    }

    pub(crate) fn applied_output_bytes(&self) -> u64 {
        self.output.applied_bytes()
    }
    pub(crate) fn applied_output(&self, bytes: usize) {
        self.output.applied(bytes);
    }

    pub(crate) fn activity_generation(&self) -> u64 {
        self.output.generation()
    }

    pub(crate) fn wait_for_activity(&self, generation: u64, deadline: std::time::Instant) {
        self.output.wait(generation, deadline);
    }

    pub fn resize(&self, columns: u16, rows: u16, width: u16, height: u16) -> IoResult<()> {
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
        #[cfg(target_os = "linux")]
        if self.exit.load(Ordering::Acquire) != -1
            && let Some(handle) = &self.group_handle
        {
            // Reaping does not release descendants that still own the slave.
            let _ = lifecycle::shutdown::signal_group(handle, nix::sys::signal::Signal::SIGKILL);
        }
        self.stop.store(true, Ordering::Release);
        self.input.close();
        self.shutdown.notify();
        #[cfg(target_os = "macos")]
        if self.supervisor.is_some() || self.io_worker.is_some() {
            self.drain_on_close();
        }
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
        if let Some(io_worker) = self.io_worker.take() {
            io_worker.join();
        }
    }
}

#[cfg(target_os = "macos")]
impl Pty {
    // XNU waits for the slave output queue before publishing NOTE_EXIT.
    // After cancelling delivery, drain the master while the supervisor
    // hangs up the child. A full output queue must not block join.
    fn drain_on_close(&self) {
        use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
        use std::{io::Read, os::fd::AsFd};

        if self.exit.load(Ordering::Acquire) != -1 {
            return;
        }
        // A descendant may retain a silent slave after the leader exits.
        let wake = Notification::new().ok().map(Arc::new);
        if let Some(event) = wake.clone() {
            self.output.set_waker(Arc::new(move || event.notify()));
        }
        let mut master = self.master.as_ref();
        let mut buf = [0; 8192];
        while self.exit.load(Ordering::Acquire) == -1 {
            match master.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
            let mut fds = [
                PollFd::new(master.as_fd(), PollFlags::POLLIN),
                PollFd::new(
                    wake.as_deref().map_or(master.as_fd(), AsFd::as_fd),
                    PollFlags::POLLIN,
                ),
            ];
            match poll(&mut fds, PollTimeout::NONE) {
                Ok(_) => {
                    if let Some(event) = &wake {
                        let _ = event.drain();
                    }
                }
                Err(nix::errno::Errno::EINTR) => {}
                Err(_) => break,
            }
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

pub fn validate_shell(shell: &str) -> Result<(), String> {
    if shell.as_bytes().contains(&0) {
        return Err("shell path contains NUL".into());
    }
    if !Path::new(shell).is_absolute() {
        return Err("shell path must be absolute".into());
    }
    Ok(())
}
