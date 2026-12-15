use super::Worker;
use super::{
    Pty, input,
    lifecycle::{self, signal_session},
    notification::Notification,
    output,
};
#[cfg(feature = "transport-experiment")]
use crate::transport_experiment::{self, Backend};
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
    sys::{signal::Signal, wait::waitpid},
    unistd::{Pid, setsid},
};
use std::{
    fs::File,
    io,
    os::{fd::BorrowedFd, unix::process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    thread,
};

pub(super) fn spawn(
    shell: &str,
    cwd: Option<&Path>,
    size: crate::PtySize,
    shell_integration: bool,
    token: Option<&str>,
    identity: &crate::TerminalIdentity,
) -> io::Result<Pty> {
    let mut command = Command::new(shell);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let basename = Path::new(shell)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    command.arg0(format!("-{basename}"));
    spawn_command(
        command,
        size,
        Some((shell, shell_integration)),
        token,
        None,
        identity,
    )
}

/// Launch the supplied program literally, without login arguments or shell integration.
pub(super) fn command(
    command: Command,
    size: crate::PtySize,
    identity: &crate::TerminalIdentity,
) -> io::Result<Pty> {
    spawn_command(command, size, None, None, None, identity)
}

#[cfg(target_os = "linux")]
pub(super) fn resume(
    program: crate::ResumeProgram,
    size: crate::PtySize,
    token: Option<&str>,
    identity: &crate::TerminalIdentity,
) -> io::Result<Pty> {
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
    spawn_command(command, size, None, token, Some(program), identity)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn resume(
    _program: crate::ResumeProgram,
    _size: crate::PtySize,
    _token: Option<&str>,
    _identity: &crate::TerminalIdentity,
) -> io::Result<Pty> {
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
    identity: &crate::TerminalIdentity,
) -> io::Result<Pty> {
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
        .env("TERM_PROGRAM", &identity.term_program)
        .env("TERM_PROGRAM_VERSION", &identity.term_program_version)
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
    let mut pty = Pty {
        input,
        output,
        exit,
        stop,
        pid,
        master: Rc::new(master),
        shutdown,
        io_worker: None,
        supervisor: None,
        _resources: resources,
    };
    #[cfg(feature = "transport-experiment")]
    let backend = transport_experiment::current();
    #[cfg(feature = "transport-experiment")]
    if matches!(
        backend,
        Backend::Integrated | Backend::Sharded | Backend::Unified
    ) {
        let process = lifecycle::Process::new(
            child,
            monitor,
            monitor_master,
            pty.shutdown.clone(),
            pty.exit.clone(),
            pty.output.clone(),
        );
        let io = (io_master, writes, pty.output.clone());
        pty.io_worker = Some(Worker::Group(super::group::start(
            process,
            Some(io),
            backend,
        )?));
        return Ok(pty);
    }
    let io_stop = pty.stop.clone();
    let reads = pty.output.clone();
    #[cfg(any(not(feature = "shared-io"), feature = "transport-experiment"))]
    let dedicated = |master, writes, reads, stop| {
        thread::Builder::new()
            .name("terminal-engine-pty-io".into())
            .spawn(move || super::worker::io_loop(master, writes, reads, stop))
            .map(Worker::Thread)
    };
    #[cfg(feature = "transport-experiment")]
    let io_start = if backend == Backend::Mio {
        super::shared::start(io_master, writes, reads, io_stop).map(Worker::Mio)
    } else {
        dedicated(io_master, writes, reads, io_stop)
    };
    #[cfg(all(not(feature = "transport-experiment"), feature = "shared-io"))]
    let io_start = super::shared::start(io_master, writes, reads, io_stop).map(Worker::Mio);
    #[cfg(not(any(feature = "transport-experiment", feature = "shared-io")))]
    let io_start = dedicated(io_master, writes, reads, io_stop);
    pty.io_worker = Some(match io_start {
        Ok(worker) => worker,
        Err(error) => {
            if unreaped {
                signal_session(pid, &monitor_master, Signal::SIGKILL);
                let _ = child.wait();
            }
            return Err(error);
        }
    });
    let child_exit = pty.exit.clone();
    let child_shutdown = pty.shutdown.clone();
    let child_output = pty.output.clone();
    #[cfg(feature = "transport-experiment")]
    if backend == Backend::SharedSupervisor {
        let process = lifecycle::Process::new(
            child,
            monitor,
            monitor_master,
            child_shutdown,
            child_exit,
            child_output,
        );
        pty.supervisor = Some(Worker::Group(super::group::start(process, None, backend)?));
        return Ok(pty);
    }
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
    pty.supervisor = Some(match supervisor {
        Ok(worker) => Worker::Thread(worker),
        Err(error) => {
            pty.stop.store(true, Ordering::Release);
            pty.input.close();
            if !unreaped {
                return Err(error);
            }
            signal_session(pid, &pty.master, Signal::SIGKILL);
            // Failed thread creation drops its closure and Child without reaping.
            loop {
                match waitpid(Pid::from_raw(pid as i32), None) {
                    Err(Errno::EINTR) => continue,
                    _ => break,
                }
            }
            return Err(error);
        }
    });
    Ok(pty)
}
