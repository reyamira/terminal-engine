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
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let mut gates = Vec::new();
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
        gates.push(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap(),
        );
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
