use super::{exit_monitor, watch_pid};
use crate::{ProcessTermination, PtySize, pty::Pty};
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, FdFlag, fcntl},
    unistd::Pid,
};
use std::{
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command},
    sync::{Arc, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(3);

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        // The unreaped child still reserves the numeric ID used by kill.
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

#[test]
fn exit_monitor_accepts_an_already_exited_child() {
    let mut child = OwnedChild(
        Command::new("/bin/sh")
            .env_clear()
            .args(["-c", "exit 29"])
            .spawn()
            .unwrap(),
    );
    loop {
        let mut status = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: waitid initializes the provided siginfo storage. WNOWAIT
        // leaves this owned child's PID reserved until exit_monitor reaps it.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.0.id(),
                status.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if result == 0 {
            break;
        }
        assert_eq!(Errno::last(), Errno::EINTR);
    }
    assert_eq!(
        watch_pid(Pid::from_raw(child.0.id() as i32))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ESRCH),
    );
    assert!(exit_monitor(&mut child.0).unwrap().is_none());
    // Spawn must leave the cached status available to either supervisor.
    assert_eq!(child.0.wait().unwrap().code(), Some(29));
}

#[cfg(feature = "transport-experiment")]
#[test]
fn mio_observes_and_rearms_a_nested_process_kqueue() {
    use mio::{Events, Interest, Poll, Token, unix::SourceFd};

    use std::process::Stdio;
    let mut child = OwnedChild(
        Command::new("/bin/sh")
            .env_clear()
            .args(["-c", "read -r line; exit 23"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let monitor = exit_monitor(&mut child.0).unwrap().unwrap();
    let fd = monitor.as_raw_fd();
    let mut poll = Poll::new().unwrap();
    let token = Token(17);
    poll.registry()
        .register(&mut SourceFd(&fd), token, Interest::READABLE)
        .unwrap();
    drop(child.0.stdin.take());
    let mut events = Events::with_capacity(4);
    let mut wait = |poll: &mut Poll| {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "nested process monitor did not wake");
            match poll.poll(&mut events, Some(remaining)) {
                Ok(())
                    if events
                        .iter()
                        .any(|event| event.token() == token && event.is_readable()) =>
                {
                    break;
                }
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => panic!("nested process monitor failed: {error}"),
            }
        }
    };
    wait(&mut poll);
    // NOTE_EXIT precedes SZOMB on Darwin. If try_wait is still pending, the
    // shared reactor must recheck the undrained inner queue through EV_ADD.
    poll.registry()
        .reregister(&mut SourceFd(&fd), token, Interest::READABLE)
        .unwrap();
    wait(&mut poll);
    assert_eq!(child.0.wait().unwrap().code(), Some(23));
    // Mio deletes WRITE as well as READ; the unused WRITE filter is ENOENT,
    // not EINVAL, and must not prevent cleanup of this nested descriptor.
    poll.registry().deregister(&mut SourceFd(&fd)).unwrap();
}

#[test]
fn quiet_exit_and_hangup_escalation_complete() {
    #[cfg(feature = "transport-experiment")]
    for backend in [
        crate::transport_experiment::Backend::Dedicated,
        crate::transport_experiment::Backend::Sharded,
    ] {
        crate::transport_experiment::with_backend(backend, || {
            assert_quiet_exit();
        });
        assert_hangup_escalation(Some(backend));
    }
    #[cfg(not(feature = "transport-experiment"))]
    {
        assert_quiet_exit();
        assert_hangup_escalation();
    }
}

fn command(script: &str, control: UnixStream) -> Command {
    let mut command = Command::new("/bin/bash");
    command
        .env_clear()
        .env("CONTROL", control.as_raw_fd().to_string())
        .args(["--noprofile", "--norc", "-c", script]);
    // SAFETY: pre_exec only changes CLOEXEC on the child copy of this socket.
    unsafe {
        command.pre_exec(move || {
            fcntl(&control, FcntlArg::F_SETFD(FdFlag::empty())).map_err(io::Error::from)?;
            Ok(())
        });
    }
    command
}

fn spawn(command: Command) -> Pty {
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
    .unwrap()
}

fn assert_quiet_exit() {
    use std::io::Write;

    let (mut control, child_control) = UnixStream::pair().unwrap();
    let pty = spawn(command(r#"read -r -u "$CONTROL"; exit 37"#, child_control));
    let (wake, ready) = mpsc::channel();
    pty.output.set_waker(Arc::new(move || {
        let _ = wake.send(());
    }));
    control.write_all(b"exit\n").unwrap();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if pty.exit.load(Ordering::Acquire) != -1 {
            break;
        }
        ready
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    assert_eq!(pty.exit.load(Ordering::Acquire), 37);
}

fn assert_hangup_escalation(
    #[cfg(feature = "transport-experiment")] backend: Option<crate::transport_experiment::Backend>,
) {
    let (mut control, child_control) = UnixStream::pair().unwrap();
    control.set_read_timeout(Some(TIMEOUT)).unwrap();
    let (stop, stopping) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    thread::spawn(move || {
        let command = command(
            r#"trap '' HUP; printf R >&"$CONTROL"; read -r -u "$CONTROL""#,
            child_control,
        );
        #[cfg(feature = "transport-experiment")]
        let pty = crate::transport_experiment::with_backend(backend.unwrap(), || spawn(command));
        #[cfg(not(feature = "transport-experiment"))]
        let pty = spawn(command);
        let exit = pty.exit.clone();
        let _ = stopping.recv_timeout(TIMEOUT);
        drop(pty);
        let _ = finished.send(ProcessTermination::decode(exit.load(Ordering::Acquire)));
    });
    let mut marker = [0];
    control.read_exact(&mut marker).unwrap();
    assert_eq!(marker, *b"R");
    stop.send(()).unwrap();
    assert!(matches!(
        done.recv_timeout(TIMEOUT).unwrap(),
        Some(ProcessTermination::Signaled {
            signal: libc::SIGKILL,
            ..
        })
    ));
}
