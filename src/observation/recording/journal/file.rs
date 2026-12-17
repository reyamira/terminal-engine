use super::JournalDurability;
use std::{
    io::{self, Write},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
};

type Failure = (io::ErrorKind, String);
#[derive(Default)]
struct Status {
    pending_bytes: usize,
    failure: Option<Failure>,
}
impl Status {
    fn check(&self) -> io::Result<()> {
        self.failure.as_ref().map_or(Ok(()), |(kind, message)| {
            Err(io::Error::new(*kind, message.clone()))
        })
    }
    fn fail(&mut self, error: &io::Error) {
        if self.failure.is_none() {
            self.failure = Some((error.kind(), error.to_string()));
        }
    }
}
enum Message {
    Frame(Vec<u8>),
    Flush(mpsc::Sender<io::Result<()>>),
}

/// Bounded file-worker storage used by `JournalWriter::create`.
/// Normal writes only try to enqueue. `flush` explicitly waits for synchronization.
/// Dropping storage disconnects the worker; it drains and syncs without joining.
pub struct JournalFileWriter {
    sender: SyncSender<Message>,
    status: Arc<Mutex<Status>>,
    max_pending_bytes: usize,
}
impl JournalFileWriter {
    pub(super) fn spawn<W: Write + Send + 'static>(
        writer: W,
        max_pending_frames: usize,
        max_pending_bytes: usize,
        durability: JournalDurability,
        sync: fn(&mut W) -> io::Result<()>,
    ) -> io::Result<Self> {
        if max_pending_frames == 0 || max_pending_bytes == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "journal queue limits must be nonzero",
            ));
        }
        if matches!(
            durability,
            JournalDurability::GroupCommit { max_frames: 0, .. }
                | JournalDurability::GroupCommit { max_bytes: 0, .. }
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "journal group limits must be nonzero",
            ));
        }
        let (sender, receiver) = mpsc::sync_channel(max_pending_frames);
        let status = Arc::new(Mutex::new(Status::default()));
        let worker_status = status.clone();
        thread::Builder::new()
            .name("terminal-journal".into())
            .spawn(move || {
                run(writer, receiver, worker_status, durability, sync);
            })?;
        Ok(Self {
            sender,
            status,
            max_pending_bytes,
        })
    }

    pub(super) fn check(&self) -> io::Result<()> {
        self.status.lock().unwrap().check()
    }

    pub(super) fn enqueue(&mut self, bytes: &mut Vec<u8>) -> io::Result<()> {
        let length = bytes.len();
        {
            let mut status = self.status.lock().unwrap();
            status.check()?;
            if length > self.max_pending_bytes.saturating_sub(status.pending_bytes) {
                let error = io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "journal pending-byte retention limit reached",
                );
                status.fail(&error);
                return Err(error);
            }
            status.pending_bytes += length;
        }
        let message = Message::Frame(std::mem::take(bytes));
        match self.sender.try_send(message) {
            Ok(()) => Ok(()),
            Err(error) => {
                let (message, error) = match error {
                    TrySendError::Full(message) => (
                        message,
                        io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "journal pending-frame retention limit reached",
                        ),
                    ),
                    TrySendError::Disconnected(message) => (
                        message,
                        io::Error::new(io::ErrorKind::BrokenPipe, "journal worker disconnected"),
                    ),
                };
                if let Message::Frame(frame) = message {
                    *bytes = frame;
                }
                let mut status = self.status.lock().unwrap();
                status.pending_bytes -= length;
                status.fail(&error);
                Err(error)
            }
        }
    }
}
impl Write for JournalFileWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // Used for the small file magic. Encoded frames transfer ownership directly.
        self.enqueue(&mut bytes.to_vec())?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        // Do not short-circuit sticky failure: already accepted frames must drain.
        let (sender, receiver) = mpsc::channel();
        let result = self
            .sender
            .send(Message::Flush(sender))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "journal worker disconnected"))
            .and_then(|()| {
                receiver.recv().map_err(|_| {
                    io::Error::new(io::ErrorKind::BrokenPipe, "journal worker disconnected")
                })
            })
            .and_then(|result| result);
        if let Err(error) = &result {
            self.status.lock().unwrap().fail(error);
        }
        result
    }
}

fn run<W: Write>(
    mut writer: W,
    receiver: Receiver<Message>,
    status: Arc<Mutex<Status>>,
    durability: JournalDurability,
    sync: fn(&mut W) -> io::Result<()>,
) {
    let mut failed_io = false;
    let mut deferred = None;
    while let Some(message) = deferred.take().or_else(|| receiver.recv().ok()) {
        match message {
            Message::Frame(mut bytes) => {
                let mut group_frames = 0;
                let mut group_bytes = 0;
                loop {
                    group_frames += 1;
                    group_bytes += bytes.len();
                    if !failed_io {
                        if let Err(error) = writer.write_all(&bytes) {
                            status.lock().unwrap().fail(&error);
                            failed_io = true;
                        }
                    }
                    // Release each frame before receiving another; grouping never
                    // copies payloads or retains a second buffer of encoded data.
                    drop(bytes);
                    let JournalDurability::GroupCommit {
                        max_frames,
                        max_bytes,
                    } = durability
                    else {
                        break;
                    };
                    if failed_io || group_frames >= max_frames || group_bytes >= max_bytes {
                        break;
                    }
                    match receiver.try_recv() {
                        Ok(Message::Frame(next))
                            if next.len() <= max_bytes.saturating_sub(group_bytes) =>
                        {
                            bytes = next;
                        }
                        Ok(next) => {
                            deferred = Some(next);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if !failed_io && durability != JournalDurability::OnFlush {
                    if let Err(error) = sync(&mut writer) {
                        status.lock().unwrap().fail(&error);
                        failed_io = true;
                    }
                }
                status.lock().unwrap().pending_bytes -= group_bytes;
            }
            Message::Flush(reply) => {
                if let Err(error) = sync(&mut writer) {
                    status.lock().unwrap().fail(&error);
                    failed_io = true;
                }
                let _ = reply.send(status.lock().unwrap().check());
            }
        }
    }
    // Best effort on drop. Explicit flush/stop is the durability acknowledgement.
    if let Err(error) = sync(&mut writer) {
        status.lock().unwrap().fail(&error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Trace {
        bytes: Vec<u8>,
        synced: Arc<Mutex<Vec<Vec<u8>>>>,
        fail_sync: bool,
    }
    impl Write for Trace {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.synced.lock().unwrap().push(self.bytes.clone());
            if self.fail_sync {
                return Err(io::ErrorKind::StorageFull.into());
            }
            Ok(())
        }
    }
    #[test]
    fn policies_bound_groups_and_preserve_flush_and_disconnect_barriers() {
        for (durability, expected) in [
            (
                JournalDurability::EveryFrame,
                vec![
                    "a",
                    "ab",
                    "abcc",
                    "abccdddd",
                    "abccdddd",
                    "abccdddde",
                    "abccdddde",
                ],
            ),
            (
                JournalDurability::GroupCommit {
                    max_frames: 2,
                    max_bytes: 64,
                },
                vec!["ab", "abccdddd", "abccdddd", "abccdddde", "abccdddde"],
            ),
            (
                JournalDurability::GroupCommit {
                    max_frames: 64,
                    max_bytes: 3,
                },
                vec![
                    "ab",
                    "abcc",
                    "abccdddd",
                    "abccdddd",
                    "abccdddde",
                    "abccdddde",
                ],
            ),
            (JournalDurability::OnFlush, vec!["abccdddd", "abccdddde"]),
        ] {
            let (sender, receiver) = mpsc::channel();
            for bytes in [b"a".as_slice(), b"b", b"cc", b"dddd"] {
                sender.send(Message::Frame(bytes.to_vec())).unwrap();
            }
            let (reply, flushed) = mpsc::channel();
            sender.send(Message::Flush(reply)).unwrap();
            sender.send(Message::Frame(b"e".to_vec())).unwrap();
            drop(sender);
            let status = Arc::new(Mutex::new(Status {
                pending_bytes: 9,
                failure: None,
            }));
            let synced = Arc::new(Mutex::new(Vec::new()));
            run(
                Trace {
                    bytes: Vec::new(),
                    synced: synced.clone(),
                    fail_sync: false,
                },
                receiver,
                status.clone(),
                durability,
                Write::flush,
            );
            flushed.recv().unwrap().unwrap();
            assert_eq!(
                *synced.lock().unwrap(),
                expected
                    .iter()
                    .map(|value| value.as_bytes().to_vec())
                    .collect::<Vec<_>>()
            );
            assert_eq!(status.lock().unwrap().pending_bytes, 0);
        }
    }
    #[test]
    fn synchronization_failure_is_sticky_and_never_writes_past_the_failed_barrier() {
        for durability in [
            JournalDurability::EveryFrame,
            JournalDurability::GroupCommit {
                max_frames: 64,
                max_bytes: 1024,
            },
            JournalDurability::OnFlush,
        ] {
            let (sender, receiver) = mpsc::channel();
            let mut replies = Vec::new();
            for byte in [b'a', b'b'] {
                sender.send(Message::Frame(vec![byte])).unwrap();
                let (reply, flushed) = mpsc::channel();
                sender.send(Message::Flush(reply)).unwrap();
                replies.push(flushed);
            }
            drop(sender);
            let status = Arc::new(Mutex::new(Status {
                pending_bytes: 2,
                failure: None,
            }));
            let synced = Arc::new(Mutex::new(Vec::new()));
            run(
                Trace {
                    bytes: Vec::new(),
                    synced: synced.clone(),
                    fail_sync: true,
                },
                receiver,
                status.clone(),
                durability,
                Write::flush,
            );
            for reply in replies {
                assert_eq!(
                    reply.recv().unwrap().unwrap_err().kind(),
                    io::ErrorKind::StorageFull
                );
            }
            assert!(synced.lock().unwrap().iter().all(|bytes| bytes == b"a"));
            assert_eq!(status.lock().unwrap().pending_bytes, 0);
        }
    }
    struct Blocked {
        entered: mpsc::Sender<()>,
        release: Receiver<()>,
        bytes: Arc<Mutex<Vec<u8>>>,
        fail: bool,
    }
    impl Write for Blocked {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.entered.send(()).unwrap();
            self.release.recv().unwrap();
            if self.fail {
                return Err(io::ErrorKind::StorageFull.into());
            }
            self.bytes.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn queue_retention_is_nonblocking_sticky_and_flush_drains_the_accepted_prefix() {
        for durability in [
            JournalDurability::EveryFrame,
            JournalDurability::GroupCommit {
                max_frames: 64,
                max_bytes: 1024,
            },
            JournalDurability::OnFlush,
        ] {
            for byte_limit in [true, false] {
                let (entered, ready) = mpsc::channel();
                let (release, resume) = mpsc::channel();
                let bytes = Arc::new(Mutex::new(Vec::new()));
                let mut queue = JournalFileWriter::spawn(
                    Blocked {
                        entered,
                        release: resume,
                        bytes: bytes.clone(),
                        fail: false,
                    },
                    1,
                    if byte_limit { 1 } else { 32 },
                    durability,
                    Write::flush,
                )
                .unwrap();
                queue.enqueue(&mut b"a".to_vec()).unwrap();
                ready.recv().unwrap();
                if !byte_limit {
                    queue.enqueue(&mut b"b".to_vec()).unwrap();
                }
                assert_eq!(
                    queue.enqueue(&mut b"c".to_vec()).unwrap_err().kind(),
                    io::ErrorKind::WouldBlock
                );
                assert_eq!(queue.check().unwrap_err().kind(), io::ErrorKind::WouldBlock);
                release.send(()).unwrap();
                if !byte_limit {
                    ready.recv().unwrap();
                    release.send(()).unwrap();
                }
                assert_eq!(queue.flush().unwrap_err().kind(), io::ErrorKind::WouldBlock);
                assert_eq!(
                    &*bytes.lock().unwrap(),
                    if byte_limit {
                        b"a".as_slice()
                    } else {
                        b"ab".as_slice()
                    }
                );
            }
        }
    }
    #[test]
    fn worker_write_failure_reaches_explicit_flush_without_retry() {
        for durability in [
            JournalDurability::EveryFrame,
            JournalDurability::GroupCommit {
                max_frames: 64,
                max_bytes: 1024,
            },
            JournalDurability::OnFlush,
        ] {
            let (entered, ready) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let bytes = Arc::new(Mutex::new(Vec::new()));
            let mut queue = JournalFileWriter::spawn(
                Blocked {
                    entered,
                    release: resume,
                    bytes: bytes.clone(),
                    fail: true,
                },
                2,
                32,
                durability,
                Write::flush,
            )
            .unwrap();
            queue.enqueue(&mut b"lost".to_vec()).unwrap();
            ready.recv().unwrap();
            release.send(()).unwrap();
            assert_eq!(
                queue.flush().unwrap_err().kind(),
                io::ErrorKind::StorageFull
            );
            assert_eq!(
                queue.enqueue(&mut b"retry".to_vec()).unwrap_err().kind(),
                io::ErrorKind::StorageFull
            );
            assert!(bytes.lock().unwrap().is_empty());
        }
    }
}
