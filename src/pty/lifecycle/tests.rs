use super::{foreground_group, watch_pid};
use crate::{PtySize, pty::Pty};
use nix::{
    fcntl::{FcntlArg, FdFlag, fcntl},
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use std::{
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::Command,
    sync::{atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};

#[test]
fn drop_kills_hup_ignoring_foreground_job_after_shell_exits() {
    #[cfg(feature = "transport-experiment")]
    thread::scope(|scope| {
        use crate::transport_experiment::Backend;
        for backend in [
            None,
            Some(Backend::Integrated),
            Some(Backend::SharedSupervisor),
            Some(Backend::Sharded),
            Some(Backend::Unified),
        ] {
            scope.spawn(move || assert_foreground_shutdown(backend));
        }
    });
    #[cfg(not(feature = "transport-experiment"))]
    assert_foreground_shutdown();
}

fn assert_foreground_shutdown(
    #[cfg(feature = "transport-experiment")] backend: Option<crate::transport_experiment::Backend>,
) {
    const TIMEOUT: Duration = Duration::from_secs(3);
    let (mut control, job_control) = UnixStream::pair().unwrap();
    control.set_read_timeout(Some(TIMEOUT)).unwrap();
    let (started, ready) = mpsc::channel();
    let (stop, stopping) = mpsc::channel();
    let (finished, done) = mpsc::channel();

    // The owner thread bounds the test even if Drop blocks. A failed assertion
    // closes the control socket, releasing the job without a numeric PID kill.
    thread::spawn(move || {
        let mut command = Command::new("/bin/bash");
        command.env_clear().env("CONTROL", job_control.as_raw_fd().to_string()).args([
            "--noprofile", "--norc", "-c",
            // A read from the PTY would end on hangup and hide the leak. The
            // final exit prevents the shell from exec'ing its foreground job.
            r#"set -m; /bin/bash -c 'trap "" HUP; printf R >&"$CONTROL"; read -r -u "$CONTROL"'; exit 42"#,
        ]);
        // SAFETY: only clear CLOEXEC on the child copy of the owned socket.
        unsafe {
            command.pre_exec(move || {
                fcntl(&job_control, FcntlArg::F_SETFD(FdFlag::empty())).map_err(io::Error::from)?;
                Ok(())
            });
        }
        let spawn = || {
            Pty::command(
                command,
                PtySize {
                    columns: 80,
                    rows: 24,
                    width: 640,
                    height: 384,
                },
                &crate::TerminalIdentity::default(),
            )
        };
        #[cfg(feature = "transport-experiment")]
        let pty = match backend {
            Some(backend) => crate::transport_experiment::with_backend(backend, spawn),
            None => spawn(),
        }
        .unwrap();
        #[cfg(not(feature = "transport-experiment"))]
        let pty = spawn().unwrap();
        let exit = pty.exit.clone();
        started
            .send((pty.pid, pty.master.try_clone().unwrap()))
            .unwrap();
        let _ = stopping.recv_timeout(TIMEOUT);
        drop(pty);
        let _ = finished.send(exit.load(Ordering::Acquire));
    });

    let (shell, master) = ready.recv_timeout(TIMEOUT).unwrap();
    let mut marker = [0];
    control.read_exact(&mut marker).unwrap();
    assert_eq!(marker, *b"R");
    let foreground = foreground_group(&master, shell).unwrap();
    assert_ne!(foreground.as_raw(), shell as i32);
    let job = watch_pid(foreground).unwrap();
    let mut fds = [PollFd::new(job.as_fd(), PollFlags::POLLIN)];
    assert_eq!(poll(&mut fds, PollTimeout::ZERO).unwrap(), 0);

    let deadline = Instant::now() + TIMEOUT;
    stop.send(()).unwrap();
    // The shell died on hangup, not via escalation or normal job completion.
    assert_eq!(
        crate::termination::ProcessTermination::decode(done.recv_timeout(TIMEOUT).unwrap()),
        Some(crate::termination::ProcessTermination::Signaled {
            signal: libc::SIGHUP,
            core_dumped: false,
        })
    );
    let limit = PollTimeout::try_from(deadline.saturating_duration_since(Instant::now())).unwrap();
    assert_eq!(
        poll(&mut fds, limit).unwrap(),
        1,
        "foreground job survived Drop"
    );
    assert!(fds[0].revents().unwrap().contains(PollFlags::POLLIN));
}
