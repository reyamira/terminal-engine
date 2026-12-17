use super::super::{Client, Live, Pool};
use super::*;
use crate::transport::pty::{Notification, input, io as pty_io, lifecycle, output};
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use std::{
    fs::File,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::{
        LazyLock,
        atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering},
        mpsc::Sender,
    },
};

struct Observed {
    input: input::Input,
    output: output::Output,
    exit: Arc<AtomicI32>,
    done: Receiver<()>,
    shutdown: Arc<Notification>,
}

fn node(invalid_master: bool) -> (Node, Observed) {
    let pty = nix::pty::openpty(None, None).unwrap();
    let master = Arc::new(File::from(pty.master));
    fcntl(master.as_ref(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).unwrap();
    let slave = File::from(pty.slave);
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "read -r line"])
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
    // SAFETY: the child only creates its own session before exec.
    unsafe {
        command.pre_exec(|| {
            nix::unistd::setsid().map_err(io::Error::from)?;
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    drop(command);
    let monitor = lifecycle::exit_monitor(&mut child).unwrap().map(Arc::new);
    let shutdown = Arc::new(Notification::new().unwrap());
    let output = output::Output::new().unwrap();
    output.read(&mut b"retained output".as_slice()).unwrap();
    let exit = Arc::new(AtomicI32::new(-1));
    let process = lifecycle::Process::new(
        child,
        monitor,
        master.clone(),
        shutdown.clone(),
        exit.clone(),
        output.clone(),
        Default::default(),
    );
    let (input, consumer) = input::channel().unwrap();
    input.submit(b"pending input").unwrap();
    let io_master = if invalid_master {
        Arc::new(File::open("/dev/null").unwrap())
    } else {
        master
    };
    let (complete, done) = mpsc::channel();
    (
        Node {
            process,
            io: Some(pty_io::State::new(io_master, consumer, output.clone())),
            reaped: false,
            shutting_down: false,
            fresh: true,
            live: Live::default(),
            _complete: complete,
        },
        Observed {
            input,
            output,
            exit,
            done,
            shutdown,
        },
    )
}

fn reactor() -> (Reactor, Sender<Node>) {
    let (commands, receiver) = mpsc::channel();
    (
        Reactor {
            poll: Poll::new().unwrap(),
            events: Events::with_capacity(16),
            commands: receiver,
            nodes: HashMap::new(),
            ready: VecDeque::new(),
            deadlines: BTreeSet::new(),
            next_id: 1,
        },
        commands,
    )
}

#[test]
fn fatal_poll_failure_reaches_active_and_queued_nodes_before_reaping() {
    let (mut reactor, commands) = reactor();
    let accepting = Mutex::new(true);
    let mut observed = Vec::new();
    for _ in 0..2 {
        let (node, state) = node(false);
        commands
            .send(node)
            .unwrap_or_else(|_| panic!("accept active node"));
        observed.push(state);
    }
    let mut queued = Vec::new();
    for _ in 0..2 {
        let (node, state) = node(false);
        queued.push(node);
        observed.push(state);
    }
    let all_failed_before_reap = Arc::new(AtomicBool::new(false));
    let failed = all_failed_before_reap.clone();
    let inputs: Vec<_> = observed.iter().map(|state| state.input.clone()).collect();
    observed[0].output.set_waker(Arc::new(move || {
        failed.store(
            inputs.iter().all(|input| input.check_error().is_err()),
            Ordering::Release,
        );
    }));
    let error = reactor
        .run_poll(|_, _, _| {
            for node in queued.drain(..) {
                commands
                    .send(node)
                    .unwrap_or_else(|_| panic!("accept queued node"));
            }
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared poll failed",
            ))
        })
        .unwrap_err();
    reactor.fail(error, &accepting);
    assert!(!*accepting.lock().unwrap());
    assert!(all_failed_before_reap.load(Ordering::Acquire));
    for state in observed {
        let error = state.input.check_error().unwrap_err();
        assert_eq!(
            error.kind(),
            crate::ErrorKind::Io(io::ErrorKind::PermissionDenied)
        );
        assert_eq!(error.to_string(), "shared poll failed");
        assert!(state.input.submit(b"must not replay").is_err());
        assert!(
            crate::termination::ProcessTermination::decode(state.exit.load(Ordering::Acquire))
                .is_some()
        );
        assert_eq!(state.done.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert!(!state.output.can_read());
        let chunk = state.output.take().unwrap();
        assert_eq!(&chunk.bytes[..chunk.used], b"retained output");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn registration_failure_does_not_fail_a_peer_on_the_same_shard() {
    let (mut reactor, commands) = reactor();
    let (bad, bad_state) = node(true);
    let (good, good_state) = node(false);
    commands
        .send(bad)
        .unwrap_or_else(|_| panic!("accept bad node"));
    commands
        .send(good)
        .unwrap_or_else(|_| panic!("accept good node"));
    let error = reactor
        .run_poll(|_, _, _| {
            assert!(bad_state.input.check_error().is_err());
            assert_eq!(
                bad_state.done.try_recv(),
                Err(mpsc::TryRecvError::Disconnected)
            );
            assert!(good_state.input.check_error().is_ok());
            good_state.input.submit(b"peer remains writable").unwrap();
            assert_eq!(good_state.exit.load(Ordering::Acquire), -1);
            Err(io::Error::other("stop test reactor"))
        })
        .unwrap_err();
    reactor.fail(error, &Mutex::new(true));
}

#[test]
fn pool_replaces_a_failed_shard_before_accepting_another_session() {
    static POOL: LazyLock<Pool> = LazyLock::new(Pool::new);
    let (mut reactor, commands) = reactor();
    let accepting = Arc::new(Mutex::new(true));
    let old = Arc::new(Client {
        commands,
        wake: mio::Waker::new(reactor.poll.registry(), WAKE).unwrap(),
        live: Arc::new(AtomicUsize::new(0)),
        accepting: accepting.clone(),
    });
    let (failed, failed_state) = node(false);
    old.send(failed)
        .unwrap_or_else(|_| panic!("accept failed node"));
    reactor.fail(io::Error::other("shared poll failed"), &accepting);
    POOL.slots.lock().unwrap()[0] = Some(old.clone());
    let (next, next_state) = node(false);
    crate::transport::with_shard_limit(1, || POOL.start(next)).unwrap();
    let replacement = POOL.slots.lock().unwrap()[0].take().unwrap();
    assert!(!Arc::ptr_eq(&old, &replacement));
    assert!(*replacement.accepting.lock().unwrap());
    assert!(next_state.input.check_error().is_ok());
    assert!(failed_state.input.check_error().is_err());
    drop(replacement);
    // A readiness wake lets the loop observe channel disconnection.
    next_state.shutdown.notify();
    assert_eq!(
        next_state.done.recv_timeout(Duration::from_secs(2)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert!(
        crate::termination::ProcessTermination::decode(next_state.exit.load(Ordering::Acquire))
            .is_some()
    );
    assert_eq!(POOL.live.load(Ordering::Relaxed), 0);
}
