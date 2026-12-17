use crate::{Session, SessionOptions};
use std::{
    io,
    num::NonZeroUsize,
    process::Command,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

struct HeldInput {
    started: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

impl io::Read for HeldInput {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        self.started.send(()).unwrap();
        self.release
            .recv_timeout(Duration::from_secs(5))
            .map_err(io::Error::other)?;
        Ok(0)
    }
}

#[test]
fn stalled_submissions_and_full_queues_do_not_block_another_pty() {
    use crate::transport::{Backend::*, with_backend};
    for backend in [Dedicated, Sharded] {
        with_backend(backend, check_stalled_producers);
    }
}

fn check_stalled_producers() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let mut gates = Vec::new();
    let mut readers = Vec::new();
    let shell = |script: &str| {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        Session::spawn_command(SessionOptions::default(), cmd).unwrap()
    };
    let mut blocked = Vec::new();
    let mut producers = Vec::new();
    for i in 0..2 {
        let path = dir.path().join(i.to_string());
        nix::unistd::mkfifo(
            &path,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .unwrap();
        let (reader, writer) = gate_pair(&path);
        readers.push(reader);
        gates.push(writer);
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "read -r gate < \"$1\"; printf start; read -r line; printf end",
            "sh",
        ])
        .arg(path);
        let mut session = Session::spawn_command(SessionOptions::default(), cmd).unwrap();
        let mut limits = session.resource_limits().unwrap();
        limits.output_buffer_bytes = NonZeroUsize::new(1);
        session.set_resource_limits(limits).unwrap();
        let input = session.pty.as_ref().unwrap().input.clone();
        let (started, entered) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let producer =
            std::thread::spawn(move || input.submit_reader(&mut HeldInput { started, release }));
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        producers.push((resume, producer));
        blocked.push(session);
    }
    let (tx, rx) = mpsc::channel();
    for session in &mut blocked {
        let tx = tx.clone();
        session.set_waker(Arc::new(move || {
            let _ = tx.send(());
        }));
    }
    // Wake each worker with actual output while its input queue is locked.
    let deadline = Instant::now() + Duration::from_secs(2);
    for gate in &mut gates {
        gate.write_all(b"go\n").unwrap();
    }
    while blocked
        .iter()
        .any(|session| session.pending_output_bytes() == 0)
    {
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    for session in &blocked {
        assert_eq!(session.pending_output_bytes(), 1);
    }
    let mut peer = shell("read -r line; test \"$line\" = probe");
    peer.set_waker(Arc::new(move || {
        let _ = tx.send(());
    }));
    peer.send(b"probe\n").unwrap();
    loop {
        peer.tick().unwrap();
        if !peer.is_alive() && peer.output_drained() {
            break;
        }
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    assert_eq!(peer.info().exit_code, Some(0));
    // Closing a full session must not wait for its stalled input producer.
    drop(blocked.pop().unwrap());
    let (release, closed) = producers.pop().unwrap();
    release.send(()).unwrap();
    assert_eq!(
        closed.join().unwrap().unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    for (resume, producer) in producers {
        resume.send(()).unwrap();
        producer.join().unwrap().unwrap();
    }
    for session in &mut blocked {
        session.send(b"finish\n").unwrap();
    }
    for session in &mut blocked {
        while session.is_alive() || !session.output_drained() {
            session.tick().unwrap();
            if session.is_alive() || !session.output_drained() {
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
            }
        }
        assert!(session.read("screen", "plain").unwrap().contains("end"));
    }
}

// Opening both FIFO directions together can block on Darwin.
fn gate_pair(path: &std::path::Path) -> (std::fs::File, std::fs::File) {
    use std::os::unix::fs::OpenOptionsExt;
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .unwrap();
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .unwrap();
    (reader, writer)
}

#[test]
fn child_exit_and_pty_eof_are_independent_even_at_capacity() {
    use crate::transport::{Backend::*, with_backend};
    use std::io::Write;
    for backend in [Dedicated, Sharded] {
        for exit_first in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("gate");
            nix::unistd::mkfifo(
                &path,
                nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
            )
            .unwrap();
            let (_reader, mut gate) = gate_pair(&path);
            let mut cmd = Command::new("/bin/sh");
            let darwin_exit = cfg!(target_os = "macos") && exit_first;
            let script = if darwin_exit {
                // XNU drains and revokes the slave on leader exit. Fill the
                // user queue exactly, leaving nothing in the kernel queue.
                "read -r start < \"$1\"; printf x; exit 7"
            } else if exit_first {
                // The descendant holds the slave open until the owner observes exit.
                // Force the command and its explicit status through separate
                // one-byte turns after reaping. The shell exits with another code.
                concat!(
                    "trap '' HUP; read -r start; ",
                    "printf '\\033]3008;start=c;type=command\\007\\033]133;C\\007early'; ",
                    "(read -r gate < \"$1\"; ",
                    "printf 'late\\033]133;D;23\\007\\033]3008;end=c;status=23\\007') & exit 7"
                )
            } else if cfg!(target_os = "macos") {
                // Closing stdio alone does not reliably detach a Darwin
                // controlling terminal. Revoke this child's own slave, as
                // XNU does on leader exit, then keep the leader alive.
                r#"exec /usr/bin/python3 -c '
import ctypes, os, signal, sys
signal.signal(signal.SIGHUP, signal.SIG_IGN)
with open(sys.argv[1]) as gate:
    if ctypes.CDLL(None).revoke(os.ttyname(0).encode()) != 0:
        sys.exit(1)
    gate.readline()
sys.exit(7)
' "$1""#
            } else {
                // Replace the shell so saved descriptors for its internal
                // redirections cannot keep the slave open while we wait.
                "exec /bin/sh -c 'read -r gate; exit 7' < \"$1\" >/dev/null 2>&1"
            };
            cmd.args(["-c", script, "sh"]).arg(path);
            let mut session = with_backend(backend, || {
                Session::spawn_command(SessionOptions::default(), cmd)
            })
            .unwrap();
            let (tx, rx) = mpsc::channel();
            session.set_waker(Arc::new(move || {
                let _ = tx.send(());
            }));
            let deadline = Instant::now() + Duration::from_secs(3);
            let wake = || {
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or_else(|err| panic!("{backend:?}, exit_first={exit_first}: {err}"))
            };
            if exit_first {
                let mut limits = session.resource_limits().unwrap();
                limits.output_buffer_bytes = NonZeroUsize::new(1);
                session.set_resource_limits(limits).unwrap();
                if darwin_exit {
                    gate.write_all(b"go\n").unwrap();
                } else {
                    session.send(b"go\n").unwrap();
                }
                while session.is_alive() || session.pending_output_bytes() == 0 {
                    wake();
                }
                assert_eq!(session.pending_output_bytes(), 1);
                assert!(!session.output_drained());
            } else {
                while !session.output_drained() {
                    wake();
                }
                assert!(session.is_alive());
            }
            if !darwin_exit {
                gate.write_all(b"go\n").unwrap();
            }
            loop {
                session.tick().unwrap();
                if !session.is_alive() && session.output_drained() {
                    break;
                }
                wake();
            }
            assert_eq!(
                session.termination(),
                Some(crate::ProcessTermination::Exited { code: 7 })
            );
            if exit_first {
                assert!(
                    session
                        .read("screen", "plain")
                        .unwrap()
                        .contains(if darwin_exit { "x" } else { "earlylate" })
                );
                if !darwin_exit {
                    let command = session.last_completed_command().unwrap();
                    assert!(command.started_at.is_some());
                    assert_eq!(command.exit_code, Some(23));
                    let state = session.intelligence();
                    assert_eq!(state.context_exit.unwrap().status, Some(23));
                    assert!(state.contexts.is_empty());
                }
            }
        }
    }
}
