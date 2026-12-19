//! Shared process ownership for native workers and host-authorized PTY I/O.
use super::{Notification, lifecycle, output, shell};
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
    sys::{signal::Signal, wait::waitpid},
    unistd::{Pid, setsid},
};
use std::{
    fs::File,
    io,
    os::{
        fd::{BorrowedFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicI32, Ordering},
    },
    thread::{self, JoinHandle},
};

pub(super) struct Spawned {
    pub(super) child: Child,
    pub(super) master: Arc<File>,
    pub(super) monitor: Option<Arc<OwnedFd>>,
    pub(super) unreaped: bool,
    pub(super) resources: Option<shell::Resources>,
}

pub(super) fn launch(
    mut command: Command,
    size: crate::PtySize,
    shell: Option<(&str, bool)>,
    token: Option<&str>,
    program: Option<crate::ResumeProgram>,
    identity: &crate::TerminalIdentity,
) -> io::Result<Spawned> {
    let size = nix::pty::Winsize {
        ws_row: size.rows,
        ws_col: size.columns,
        ws_xpixel: size.width,
        ws_ypixel: size.height,
    };
    let pair = nix::pty::openpty(Some(&size), None)?;
    let master = Arc::new(File::from(pair.master));
    let slave = File::from(pair.slave);
    for fd in [master.as_ref(), &slave] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    }
    command
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("TERM_PROGRAM", &identity.term_program)
        .env("TERM_PROGRAM_VERSION", &identity.term_program_version)
        .env_remove("OSC7577_TOKEN");
    if let Some(token) = token {
        command.env("OSC7577_TOKEN", token);
    }
    let explicit_lang = command.get_envs().any(|(key, _)| key == "LANG");
    if !explicit_lang && std::env::var_os("LANG").is_none() {
        command.env("LANG", "C.UTF-8");
    }
    let resources = shell
        .map(|(shell, integration)| super::shell::configure(&mut command, shell, integration))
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
    // Only async-signal-safe calls run between fork and exec.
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
    let flags = OFlag::from_bits_truncate(fcntl(master.as_ref(), FcntlArg::F_GETFL)?);
    fcntl(
        master.as_ref(),
        FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK),
    )?;
    let mut child = command.spawn()?;
    let pid = child.id();
    // Command retains Stdio descriptors. Close its slave references before reading EOF.
    drop(command);
    let monitor = match lifecycle::exit_monitor(&mut child) {
        Ok(monitor) => monitor.map(Arc::new),
        Err(error) => {
            if matches!(child.try_wait(), Ok(None)) {
                lifecycle::signal_session(pid, &master, Signal::SIGKILL);
                let _ = child.wait();
            }
            return Err(error);
        }
    };
    // Darwin's late watch registration leaves the child for its supervisor.
    let unreaped = monitor.is_some() || child.try_wait()?.is_none();
    Ok(Spawned {
        child,
        master,
        monitor,
        unreaped,
        resources,
    })
}

/// A coalesced, pollable wake for a host's PTY owner.
/// Publish queued work or changed authorization before calling `notify`.
#[derive(Clone)]
pub struct NativePtyWake(Arc<Notification>);

impl NativePtyWake {
    pub fn new() -> io::Result<Self> {
        Notification::new().map(Arc::new).map(Self)
    }

    pub fn notify(&self) {
        self.0.notify();
    }

    pub fn drain(&self) -> io::Result<()> {
        self.0.drain()
    }
}

impl std::os::fd::AsFd for NativePtyWake {
    fn as_fd(&self) -> BorrowedFd<'_> {
        std::os::fd::AsFd::as_fd(self.0.as_ref())
    }
}

pub(super) struct Supervision {
    pub(super) child: Child,
    pub(super) monitor: Option<Arc<OwnedFd>>,
    pub(super) master: Arc<File>,
    pub(super) unreaped: bool,
}

pub(super) fn supervise(
    process: Supervision,
    shutdown: Arc<Notification>,
    exit: Arc<AtomicI32>,
    output: output::Output,
    gate: Arc<Mutex<bool>>,
) -> io::Result<JoinHandle<()>> {
    let Supervision {
        child,
        monitor,
        master,
        unreaped,
    } = process;
    let pid = child.id();
    let cleanup_master = master.clone();
    thread::Builder::new()
        .name("terminal-engine-pty-supervisor".into())
        .spawn(move || lifecycle::supervise(child, monitor, master, shutdown, exit, output, gate))
        .map_err(|error| {
            if unreaped {
                // Failed thread creation drops Child without reaping it.
                lifecycle::signal_session(pid, &cleanup_master, Signal::SIGKILL);
                loop {
                    match waitpid(Pid::from_raw(pid as i32), None) {
                        Err(Errno::EINTR) => continue,
                        _ => break,
                    }
                }
            }
            error
        })
}

pub(super) fn resize(master: &File, size: crate::PtySize) -> io::Result<()> {
    rustix::termios::tcsetwinsize(
        master,
        rustix::termios::Winsize {
            ws_row: size.rows,
            ws_col: size.columns,
            ws_xpixel: size.width,
            ws_ypixel: size.height,
        },
    )?;
    Ok(())
}

/// Native process ownership without an input queue or an output reader.
///
/// Hosts can enforce per-write authorization while sharing engine launch,
/// readiness-driven process reaping, resize, and bounded process shutdown.
/// The master is nonblocking. The host must preserve input order and drain output.
/// This primitive does not provide owned-session input delivery receipts.
pub struct NativePty {
    master: Arc<File>,
    exit: Arc<AtomicI32>,
    shutdown: Arc<Notification>,
    output: output::Output,
    supervisor: Option<JoinHandle<()>>,
    #[cfg(target_os = "linux")]
    group_handle: Option<Arc<OwnedFd>>,
}

impl NativePty {
    /// Launch a literal command without login arguments or shell integration.
    pub fn spawn_command(
        command: Command,
        size: crate::PtySize,
        identity: &crate::TerminalIdentity,
    ) -> io::Result<Self> {
        if size.columns == 0 || size.rows == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "PTY dimensions must be nonzero",
            ));
        }
        let output = output::Output::new()?;
        let shutdown = Arc::new(Notification::new()?);
        let exit = Arc::new(AtomicI32::new(-1));
        let spawned = launch(command, size, None, None, None, identity)?;
        #[cfg(target_os = "linux")]
        let group_handle = spawned.monitor.clone();
        let master = spawned.master;
        let supervisor = supervise(
            Supervision {
                child: spawned.child,
                monitor: spawned.monitor,
                master: master.clone(),
                unreaped: spawned.unreaped,
            },
            shutdown.clone(),
            exit.clone(),
            output.clone(),
            Default::default(),
        )?;
        Ok(Self {
            master,
            exit,
            shutdown,
            output,
            supervisor: Some(supervisor),
            #[cfg(target_os = "linux")]
            group_handle,
        })
    }

    pub fn master(&self) -> &File {
        &self.master
    }

    pub fn resize(&self, size: crate::PtySize) -> io::Result<()> {
        resize(&self.master, size)
    }

    /// Wake the host when process status changes. Registration also checks current status.
    pub fn set_waker(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.output.set_waker(wake.clone());
        if self.exit.load(Ordering::Acquire) != -1 {
            wake();
        }
    }
}

impl Drop for NativePty {
    fn drop(&mut self) {
        self.shutdown.notify();
        #[cfg(target_os = "macos")]
        drain_on_close(&self.master, &self.exit, &self.output);
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
        #[cfg(target_os = "linux")]
        if let Some(handle) = &self.group_handle {
            // The retained kernel handle stays safe after reaping and closes the exit race.
            let _ = lifecycle::shutdown::signal_group(handle, Signal::SIGKILL);
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) fn drain_on_close(master: &File, exit: &AtomicI32, output: &output::Output) {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::{io::Read, os::fd::AsFd};

    if exit.load(Ordering::Acquire) != -1 {
        return;
    }
    let wake = Notification::new().ok().map(Arc::new);
    if let Some(event) = wake.clone() {
        output.set_waker(Arc::new(move || event.notify()));
    }
    let mut master = master;
    let mut buffer = [0; 8192];
    while exit.load(Ordering::Acquire) == -1 {
        match master.read(&mut buffer) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
        let mut descriptors = [
            PollFd::new(master.as_fd(), PollFlags::POLLIN),
            PollFd::new(
                wake.as_deref().map_or(master.as_fd(), AsFd::as_fd),
                PollFlags::POLLIN,
            ),
        ];
        match poll(&mut descriptors, PollTimeout::NONE) {
            Ok(_) => {
                if let Some(event) = &wake {
                    let _ = event.drain();
                }
            }
            Err(Errno::EINTR) => {}
            Err(_) => break,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{io::Read, sync::mpsc, time::Duration};

    #[test]
    fn exit_reaps_the_child_without_waiting_for_host_shutdown() -> io::Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf '%s' \"$$\""]);
        let pty = NativePty::spawn_command(
            command,
            crate::PtySize {
                columns: 32,
                rows: 3,
                width: 256,
                height: 48,
            },
            &crate::TerminalIdentity::default(),
        )?;
        let (send, receive) = mpsc::sync_channel(1);
        pty.set_waker(Arc::new(move || {
            let _ = send.try_send(());
        }));
        receive
            .recv_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        let mut bytes = [0; 32];
        let count = pty.master().read(&mut bytes)?;
        let pid = std::str::from_utf8(&bytes[..count])
            .map_err(io::Error::other)?
            .parse::<i32>()
            .map_err(io::Error::other)?;
        assert_eq!(waitpid(Pid::from_raw(pid), None), Err(Errno::ECHILD));
        Ok(())
    }
}
