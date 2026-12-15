use super::*;
use std::{
    io::{Read, Write},
    num::NonZeroUsize,
    os::{fd::OwnedFd, unix::net::UnixStream},
    time::Duration,
};

const DEADLINE: Duration = Duration::from_secs(2);

struct Fixture {
    input: input::Input,
    output: output::Output,
    stop: Arc<AtomicBool>,
    handle: Option<Handle>,
    peer: UnixStream,
    wakes: Receiver<()>,
}

impl Fixture {
    fn new() -> Self {
        let (master, peer) = UnixStream::pair().unwrap();
        master.set_nonblocking(true).unwrap();
        peer.set_read_timeout(Some(DEADLINE)).unwrap();
        peer.set_write_timeout(Some(DEADLINE)).unwrap();
        let (input, writes) = input::channel().unwrap();
        let output = output::Output::new().unwrap();
        output.set_max_bytes(NonZeroUsize::new(1));
        let (wake, wakes) = mpsc::channel();
        output.set_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let fd: OwnedFd = master.into();
        let handle = start(File::from(fd), writes, output.clone(), stop.clone()).unwrap();
        Self {
            input,
            output,
            stop,
            handle: Some(handle),
            peer,
            wakes,
        }
    }

    fn receive(&self, expected: u8) {
        self.wakes.recv_timeout(DEADLINE).unwrap();
        self.output.begin_service();
        let chunk = self.output.take().unwrap();
        assert_eq!(&chunk.bytes[..chunk.used], &[expected]);
        self.output.recycle(chunk);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.input.close();
        self.handle.take().unwrap().join();
    }
}

// An arbitrary caller's reader must not occupy the shared I/O service pool.
struct GatedReader {
    entered: Option<Sender<()>>,
    release: Receiver<()>,
    done: bool,
}

impl Read for GatedReader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.done || bytes.is_empty() {
            return Ok(0);
        }
        self.entered.take().unwrap().send(()).unwrap();
        self.release
            .recv()
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        self.done = true;
        bytes[0] = b'x';
        Ok(1)
    }
}

fn stall(input: input::Input) -> (Sender<()>, thread::JoinHandle<io::Result<()>>) {
    let (entered, ready) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let producer = thread::spawn(move || {
        input.submit_reader(&mut GatedReader {
            entered: Some(entered),
            release: released,
            done: false,
        })
    });
    ready.recv_timeout(DEADLINE).unwrap();
    (release, producer)
}

#[test]
fn stalled_producers_and_full_output_do_not_block_other_sessions_or_shutdown() {
    let mut stalled = Fixture::new();
    let mut rearmed = Fixture::new();
    let (release_closed, closed_producer) = stall(stalled.input.clone());
    let (release_live, live_producer) = stall(rearmed.input.clone());
    // Output readiness forces an input-queue check while both locks are held.
    stalled.peer.write_all(b"r").unwrap();
    rearmed.peer.write_all(b"r").unwrap();
    stalled.wakes.recv_timeout(DEADLINE).unwrap();
    rearmed.wakes.recv_timeout(DEADLINE).unwrap();
    let mut full = Fixture::new();
    full.peer.write_all(b"ab").unwrap();
    full.wakes.recv_timeout(DEADLINE).unwrap();
    assert_eq!(full.output.bytes(), 1);

    let mut healthy = Fixture::new();
    healthy.peer.write_all(b"z").unwrap();
    healthy.receive(b'z');
    healthy.input.submit(b"y").unwrap();
    let mut byte = [0];
    healthy.peer.read_exact(&mut byte).unwrap();
    assert_eq!(byte, *b"y");

    healthy.peer.shutdown(std::net::Shutdown::Write).unwrap();
    healthy.wakes.recv_timeout(DEADLINE).unwrap();
    assert!(healthy.output.finished());
    assert_eq!(
        healthy.input.submit(b"closed").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );

    // Teardown completes while its producer still holds the spool lock.
    let (closed, done) = mpsc::channel();
    thread::spawn(move || {
        drop(stalled);
        let _ = closed.send(());
    });
    done.recv_timeout(DEADLINE).unwrap();
    release_closed.send(()).unwrap();
    assert_eq!(
        closed_producer.join().unwrap().unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );

    // Unlocking a live producer rearms input without a timer or another submit.
    release_live.send(()).unwrap();
    live_producer.join().unwrap().unwrap();
    rearmed.peer.read_exact(&mut byte).unwrap();
    assert_eq!(byte, *b"x");

    // Returning capacity also rearms a descriptor removed while it was full.
    full.output.begin_service();
    let chunk = full.output.take().unwrap();
    assert_eq!(&chunk.bytes[..chunk.used], b"a");
    full.output.recycle(chunk);
    full.receive(b'b');
}
