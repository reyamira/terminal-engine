use crate::{ErrorKind, ProcessTermination, Session, SessionOptions, ShutdownOptions};
use std::{
    process::Command,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(2);

fn backends(test: fn()) {
    #[cfg(feature = "shared-io")]
    for backend in [
        crate::transport::Backend::Dedicated,
        crate::transport::Backend::Sharded,
    ] {
        crate::transport::with_backend(backend, test);
    }
    #[cfg(not(feature = "shared-io"))]
    test();
}

fn python(source: &str) -> (Session, mpsc::Receiver<()>) {
    let mut command = Command::new("python3");
    command.args(["-u", "-c", source]);
    let mut session = Session::spawn_command(SessionOptions::default(), command).unwrap();
    let (tx, rx) = mpsc::channel();
    session.set_waker(Arc::new(move || {
        let _ = tx.send(());
    }));
    (session, rx)
}

fn until(session: &mut Session, rx: &mpsc::Receiver<()>, condition: impl Fn(&mut Session) -> bool) {
    let deadline = Instant::now() + LIMIT;
    loop {
        session.tick().unwrap();
        if condition(session) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "PTY activity exceeded its deadline"
        );
        let at = session
            .next_deadline()
            .map_or(deadline, |at| at.min(deadline));
        match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            result => panic!("PTY did not reach the requested state: {result:?}"),
        }
    }
}

fn ready(session: &mut Session, rx: &mpsc::Receiver<()>) {
    until(session, rx, |session| {
        session.read("screen", "plain").unwrap().contains("READY")
    });
}

#[test]
fn graceful_shutdown_retains_final_output_status_and_host_waker() {
    backends(|| {
        let (mut session, rx) = python(
            "import signal,sys\ndef done(sig,frame):\n print('FINAL OUTPUT',flush=True)\n sys.exit(17)\nsignal.signal(signal.SIGHUP,done)\nprint('READY',flush=True)\nwhile True: signal.pause()\n",
        );
        ready(&mut session, &rx);
        let mut limits = session.resource_limits().unwrap();
        limits.output_buffer_bytes = std::num::NonZeroUsize::new(7);
        session.set_resource_limits(limits).unwrap();
        while rx.try_recv().is_ok() {}
        let outcome = session
            .shutdown_and_drain(ShutdownOptions {
                grace_period: Duration::from_millis(200),
                timeout: LIMIT,
            })
            .unwrap();
        assert_eq!(
            outcome.termination,
            Some(ProcessTermination::Exited { code: 17 })
        );
        assert!(outcome.output_drained && !outcome.timed_out);
        assert!(
            session
                .read("screen", "plain")
                .unwrap()
                .contains("FINAL OUTPUT")
        );
        // Shutdown must retain the registered host callback, including later requests.
        session.request_shutdown(Duration::ZERO).unwrap();
        rx.recv_timeout(LIMIT).unwrap();
        session.tick().unwrap();
    });
}

#[test]
fn shutdown_escalates_hangup_ignoring_child_on_owner_deadline() {
    backends(|| {
        let (mut session, rx) = python(
            "import signal\nsignal.signal(signal.SIGHUP,signal.SIG_IGN)\nprint('READY',flush=True)\nwhile True: signal.pause()\n",
        );
        ready(&mut session, &rx);
        let start = Instant::now();
        session.request_shutdown(Duration::from_millis(20)).unwrap();
        assert!(session.next_deadline().is_some());
        until(&mut session, &rx, |session| {
            session.termination().is_some() && session.output_drained()
        });
        assert!(start.elapsed() < LIMIT);
        assert!(matches!(
            session.termination(),
            Some(ProcessTermination::Signaled {
                signal: libc::SIGKILL,
                ..
            })
        ));
    });
}

#[cfg(target_os = "linux")]
#[test]
fn shutdown_kills_descendant_after_direct_child_was_reaped() {
    backends(|| {
        use nix::poll::{PollFd, PollFlags, poll};
        use std::os::fd::AsFd;
        let (mut session, rx) = python(
            "import os,signal\nr,w=os.pipe()\npid=os.fork()\nif pid==0:\n os.close(r)\n signal.signal(signal.SIGHUP,signal.SIG_IGN)\n os.write(w,b'R')\n os.close(w)\n while True: signal.pause()\nos.close(w)\nos.read(r,1)\nprint('CHILD',pid,flush=True)\nos._exit(23)\n",
        );
        until(&mut session, &rx, |session| {
            session.termination().is_some()
                && session.read("screen", "plain").unwrap().contains("CHILD")
        });
        assert!(!session.output_drained());
        let screen = session.read("screen", "plain").unwrap();
        let pid: i32 = screen
            .split_whitespace()
            .skip_while(|part| *part != "CHILD")
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let handle = rustix::process::pidfd_open(
            rustix::process::Pid::from_raw(pid).unwrap(),
            rustix::process::PidfdFlags::empty(),
        )
        .unwrap();
        let outcome = session
            .shutdown_and_drain(ShutdownOptions {
                grace_period: Duration::from_millis(20),
                timeout: LIMIT,
            })
            .unwrap();
        assert_eq!(
            outcome.termination,
            Some(ProcessTermination::Exited { code: 23 })
        );
        assert!(outcome.output_drained && !outcome.timed_out);
        assert_eq!(
            poll(
                &mut [PollFd::new(handle.as_fd(), PollFlags::POLLIN)],
                2000u16
            )
            .unwrap(),
            1
        );
    });
}

#[cfg(target_os = "linux")]
#[test]
fn shutdown_cleans_foreground_group_after_hangup_exits_shell() {
    backends(|| {
        let (mut session, rx) = python(
            "import os,signal\nsignal.signal(signal.SIGTTOU,signal.SIG_IGN)\nsignal.signal(signal.SIGHUP,lambda sig,frame: os._exit(19))\nr,w=os.pipe()\npid=os.fork()\nif pid==0:\n os.close(r)\n os.setpgid(0,0)\n signal.signal(signal.SIGHUP,signal.SIG_IGN)\n os.write(w,b'R')\n os.close(w)\n while True: signal.pause()\nos.close(w)\nos.read(r,1)\nos.tcsetpgrp(0,pid)\nprint('READY',flush=True)\nwhile True: signal.pause()\n",
        );
        ready(&mut session, &rx);
        let outcome = session
            .shutdown_and_drain(ShutdownOptions {
                grace_period: Duration::from_millis(20),
                timeout: LIMIT,
            })
            .unwrap();
        assert_eq!(
            outcome.termination,
            Some(ProcessTermination::Exited { code: 19 })
        );
        assert!(outcome.output_drained && !outcome.timed_out);
    });
}
#[test]
fn shutdown_drains_already_exited_process_without_replacing_status() {
    backends(|| {
        let (mut session, rx) =
            python("import os\nos.write(1,b'final-before-exit\\n')\nos._exit(31)\n");
        let deadline = Instant::now() + LIMIT;
        // Exit and the final read can wake the owner in either order. Leave
        // those bytes queued for shutdown_and_drain, not the setup loop.
        while session.termination().is_none() || session.pending_output_bytes() == 0 {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
        }
        let outcome = session
            .shutdown_and_drain(ShutdownOptions {
                grace_period: Duration::ZERO,
                timeout: LIMIT,
            })
            .unwrap();
        assert_eq!(
            outcome.termination,
            Some(ProcessTermination::Exited { code: 31 })
        );
        assert!(outcome.output_drained && !outcome.timed_out);
        assert!(
            session
                .read("screen", "plain")
                .unwrap()
                .contains("final-before-exit")
        );
    });
}

#[test]
fn shutdown_timeout_keeps_session_and_pending_escalation() {
    backends(|| {
        let (mut session, rx) = python(
            "import signal\nsignal.signal(signal.SIGHUP,signal.SIG_IGN)\nprint('READY',flush=True)\nwhile True: signal.pause()\n",
        );
        ready(&mut session, &rx);
        let outcome = session
            .shutdown_and_drain(ShutdownOptions {
                grace_period: Duration::from_millis(40),
                timeout: Duration::ZERO,
            })
            .unwrap();
        assert!(outcome.timed_out);
        assert_eq!(outcome.termination, None);
        assert!(session.is_alive() && session.next_deadline().is_some());
        until(&mut session, &rx, |session| {
            session.termination().is_some() && session.output_drained()
        });
        assert!(matches!(
            session.termination(),
            Some(ProcessTermination::Signaled {
                signal: libc::SIGKILL,
                ..
            })
        ));
    });
}

#[test]
fn shutdown_rejects_replay_and_attached_transports() {
    struct Host;
    impl std::io::Write for Host {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl crate::HostTransport for Host {
        fn resize(&mut self, _: crate::PtySize) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut replay = Session::replay(SessionOptions::default()).unwrap();
    assert_eq!(
        replay
            .shutdown_and_drain(ShutdownOptions::default())
            .unwrap_err()
            .kind(),
        ErrorKind::Unsupported
    );
    let mut attached = Session::attach(SessionOptions::default(), Host).unwrap();
    assert_eq!(
        attached
            .request_shutdown(Duration::ZERO)
            .unwrap_err()
            .kind(),
        ErrorKind::Unsupported
    );
}

#[test]
fn shutdown_timeout_bounds_continuous_output_without_discarding_it() {
    backends(|| {
        let (mut session, rx) = python(
            "import os,signal\nsignal.signal(signal.SIGHUP,signal.SIG_IGN)\nprint('READY',flush=True)\ninput()\nwhile True: os.write(1,b'x'*4096)\n",
        );
        ready(&mut session, &rx);
        session.send(b"go\n").unwrap();
        until(&mut session, &rx, |session| {
            session
                .transport_diagnostics()
                .unwrap()
                .received_output_bytes
                > 4096
        });
        let start = Instant::now();
        let outcome = session
            .shutdown_and_drain(ShutdownOptions {
                grace_period: LIMIT,
                timeout: Duration::from_millis(10),
            })
            .unwrap();
        assert!(outcome.timed_out && session.is_alive());
        assert!(start.elapsed() < LIMIT);
        assert!(
            session
                .transport_diagnostics()
                .unwrap()
                .received_output_bytes
                > 4096
        );
        // A new request shortens escalation without resetting the retained VT.
        let outcome = session
            .shutdown_and_drain(ShutdownOptions {
                grace_period: Duration::ZERO,
                timeout: LIMIT,
            })
            .unwrap();
        assert!(outcome.output_drained && !outcome.timed_out);
        assert!(matches!(
            outcome.termination,
            Some(ProcessTermination::Signaled {
                signal: libc::SIGKILL,
                ..
            })
        ));
    });
}
