use crate::ForegroundProcess;
use std::{
    fs::File,
    io,
    path::Path,
    process::Command,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    thread,
};

#[cfg(feature = "transport-experiment")]
mod group;
pub(crate) mod input;
mod lifecycle;
mod notification;
mod output;
#[cfg(any(feature = "shared-io", feature = "transport-experiment"))]
pub(crate) mod shared;
mod spawn;
#[cfg(any(not(feature = "shared-io"), feature = "transport-experiment"))]
mod worker;
pub use input::Input;
use lifecycle::foreground_group;
use notification::Notification;

enum Worker {
    Thread(thread::JoinHandle<()>),
    #[cfg(any(feature = "shared-io", feature = "transport-experiment"))]
    Mio(shared::Handle),
    #[cfg(feature = "transport-experiment")]
    Group(group::Handle),
}

impl Worker {
    fn join(self) {
        match self {
            Self::Thread(worker) => {
                let _ = worker.join();
            }
            #[cfg(any(feature = "shared-io", feature = "transport-experiment"))]
            Self::Mio(worker) => worker.join(),
            #[cfg(feature = "transport-experiment")]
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
    master: Rc<File>,
    io_worker: Option<Worker>,
    supervisor: Option<Worker>,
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
        identity: &crate::TerminalIdentity,
    ) -> io::Result<Self> {
        spawn::spawn(shell, cwd, size, shell_integration, token, identity)
    }

    /// Launch the supplied program literally, without login arguments or shell integration.
    pub(crate) fn command(
        command: Command,
        size: crate::PtySize,
        identity: &crate::TerminalIdentity,
    ) -> io::Result<Self> {
        spawn::command(command, size, identity)
    }

    #[cfg(target_os = "linux")]
    pub fn resume(
        program: crate::ResumeProgram,
        size: crate::PtySize,
        token: Option<&str>,
        identity: &crate::TerminalIdentity,
    ) -> io::Result<Self> {
        spawn::resume(program, size, token, identity)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn resume(
        _program: crate::ResumeProgram,
        _size: crate::PtySize,
        _token: Option<&str>,
        identity: &crate::TerminalIdentity,
    ) -> io::Result<Self> {
        spawn::resume(_program, _size, _token, identity)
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
    pub(super) fn take_output(&self) -> Option<output::Chunk> {
        self.output.take()
    }
    pub(super) fn recycle_output(&self, chunk: output::Chunk) {
        self.output.recycle(chunk);
    }
    pub(super) fn output_drained(&self) -> bool {
        self.output.finished()
    }
    pub(super) fn take_delivery(&self, enabled: bool) -> u64 {
        self.output.take_delivery(enabled)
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
            supervisor.join();
        }
        if let Some(io_worker) = self.io_worker.take() {
            io_worker.join();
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
