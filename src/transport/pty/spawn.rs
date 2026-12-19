use super::Worker;
#[cfg(feature = "shared-io")]
use super::lifecycle;
use super::{Pty, input, lifecycle::signal_session, notification::Notification, output, process};
#[cfg(feature = "shared-io")]
use crate::transport::{self, Backend};
use nix::sys::signal::Signal;
use std::{
    io,
    os::unix::process::CommandExt,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32},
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
    command: Command,
    size: crate::PtySize,
    shell: Option<(&str, bool)>,
    token: Option<&str>,
    program: Option<crate::ResumeProgram>,
    identity: &crate::TerminalIdentity,
) -> io::Result<Pty> {
    let (input, writes) = input::channel()?;
    let output = output::Output::new()?;
    let shutdown = Arc::new(Notification::new()?);
    let spawned = process::launch(command, size, shell, token, program, identity)?;
    let mut child = spawned.child;
    let pid = child.id();
    let master = spawned.master;
    let monitor = spawned.monitor;
    let unreaped = spawned.unreaped;
    let io_master = master.clone();
    let monitor_master = master.clone();
    #[cfg(target_os = "linux")]
    let group_handle = monitor.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let exit = Arc::new(AtomicI32::new(-1));
    let mut pty = Pty {
        input,
        output,
        exit,
        stop,
        pid,
        master,
        shutdown,
        process_gate: Default::default(),
        #[cfg(target_os = "linux")]
        group_handle,
        io_worker: None,
        supervisor: None,
        _resources: spawned.resources,
    };
    #[cfg(feature = "shared-io")]
    let backend = transport::current();
    #[cfg(feature = "shared-io")]
    if backend == Backend::Sharded && (monitor.is_some() || !unreaped) {
        let process = lifecycle::Process::new(
            child,
            monitor,
            monitor_master,
            pty.shutdown.clone(),
            pty.exit.clone(),
            pty.output.clone(),
            pty.process_gate.clone(),
        );
        let io = (io_master, writes, pty.output.clone());
        pty.io_worker = Some(Worker::Group(super::group::start(process, io)?));
        return Ok(pty);
    }
    let io_stop = pty.stop.clone();
    let reads = pty.output.clone();
    let io_start = thread::Builder::new()
        .name("terminal-engine-pty-io".into())
        .spawn(move || super::worker::io_loop(io_master, writes, reads, io_stop))
        .map(Worker::Thread);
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
    pty.supervisor = Some(process::supervise(
        process::Supervision {
            child,
            monitor,
            master: monitor_master,
            unreaped,
        },
        pty.shutdown.clone(),
        pty.exit.clone(),
        pty.output.clone(),
        pty.process_gate.clone(),
    )?);
    Ok(pty)
}
