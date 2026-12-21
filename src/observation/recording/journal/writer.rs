use super::{BorrowedEvent, Entry, HeaderRef, JournalFileWriter, JournalOptions, MAGIC, invalid};
use crate::{
    recording::{Event, Recording, Size},
    stream::{self, Data, Sink},
};
use serde::Serialize;
use std::{
    cell::RefCell,
    fs::OpenOptions,
    io::{self, Write},
    path::Path,
    rc::Rc,
    time::Duration,
};
use web_time::Instant;

/// Incremental stream sink with bounded scratch memory and no retained timeline.
/// A write failure permanently poisons this writer; recover its complete prefix.
/// Generic writers flush every frame. `create` uses a bounded nonblocking file worker.
pub struct JournalWriter<W: Write> {
    state: Rc<RefCell<Writer<W>>>,
}

/// Clones refer to the same sink. Markers use dispatch time and obey writer failure.
#[derive(Clone)]
pub struct JournalHandle {
    state: Rc<RefCell<dyn Control>>,
}
impl JournalHandle {
    pub fn marker(&self, label: &str) -> io::Result<()> {
        self.state.borrow_mut().marker(label)
    }
    /// Check asynchronous stream/marker failures without clearing them.
    pub fn check(&self) -> io::Result<()> {
        self.state.borrow().check()
    }
    /// Wait until accepted frames reach storage. File sinks also synchronize them.
    /// This drains the accepted prefix even after a sticky capture failure.
    pub fn flush(&self) -> io::Result<()> {
        self.state.borrow_mut().flush_pending()
    }
}
trait Control {
    fn marker(&mut self, label: &str) -> io::Result<()>;
    fn check(&self) -> io::Result<()>;
    fn flush_pending(&mut self) -> io::Result<()>;
}
struct Writer<W> {
    writer: W,
    commit: fn(&mut W, &mut Vec<u8>) -> io::Result<()>,
    flush_storage: fn(&mut W) -> io::Result<()>,
    check_storage: fn(&W) -> io::Result<()>,
    options: JournalOptions,
    epoch: Instant,
    previous: Duration,
    scratch: Vec<u8>,
    failure: Option<(io::ErrorKind, String)>,
    stopped: bool,
    image_transfers: bool,
}

impl<W: Write + 'static> JournalWriter<W> {
    /// Start from an empty native recording (Started, Stopped, initial checkpoint).
    /// This rejects existing timelines rather than silently discarding their history.
    pub fn new(writer: W, initial: &Recording, options: JournalOptions) -> crate::Result<Self> {
        Self::with_storage(
            writer,
            initial,
            options,
            |writer, bytes| {
                writer.write_all(bytes)?;
                writer.flush()
            },
            Write::flush,
            |_| Ok(()),
        )
    }

    fn with_storage(
        writer: W,
        initial: &Recording,
        options: JournalOptions,
        commit: fn(&mut W, &mut Vec<u8>) -> io::Result<()>,
        flush_storage: fn(&mut W) -> io::Result<()>,
        check_storage: fn(&W) -> io::Result<()>,
    ) -> crate::Result<Self> {
        initial.validate()?;
        if initial.events().len() != 2
            || initial.checkpoints().len() != 1
            || !matches!(initial.events()[1].kind, Event::Stopped)
        {
            return Err(crate::Error::data(
                "journal requires an empty initial recording",
            ));
        }
        if options.max_frame_bytes == 0 || options.max_frame_bytes > u32::MAX as usize {
            return Err(crate::Error::data("invalid journal frame limit"));
        }
        let mut state = Writer {
            writer,
            commit,
            flush_storage,
            check_storage,
            options,
            epoch: Instant::now(),
            previous: Duration::ZERO,
            scratch: Vec::new(),
            failure: None,
            stopped: false,
            image_transfers: false,
        };
        state.writer.write_all(MAGIC)?;
        (state.flush_storage)(&mut state.writer)?;
        state.frame(&HeaderRef {
            version: 2,
            size: initial.initial_size(),
            initial_viewport_row: initial.initial_viewport_row,
            checkpoint: &initial.checkpoints()[0],
        })?;
        state.flush_pending()?;
        Ok(Self {
            state: Rc::new(RefCell::new(state)),
        })
    }

    pub fn handle(&self) -> JournalHandle {
        JournalHandle {
            state: self.state.clone(),
        }
    }

    pub(crate) fn expect_image_transfers(&mut self) {
        self.state.borrow_mut().image_transfers = true;
    }
}

impl JournalWriter<JournalFileWriter> {
    /// Create a new owner-only file. Existing files and final symlinks are rejected.
    /// The caller owns the parent directory and must prevent untrusted path changes.
    /// Startup, explicit handle flush, and stream stop can wait for durability.
    /// Stream callbacks never wait for disk or queue capacity.
    pub fn create(
        path: impl AsRef<Path>,
        initial: &Recording,
        options: JournalOptions,
    ) -> crate::Result<Self> {
        let path = path.as_ref();
        let mut open = OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        let file = open.open(path)?;
        let storage = JournalFileWriter::spawn(
            file,
            options.max_pending_frames,
            options.max_pending_bytes,
            options.durability,
            |file| {
                file.flush()?;
                file.sync_data()
            },
        )?;
        let writer = Self::with_storage(
            storage,
            initial,
            options,
            JournalFileWriter::enqueue,
            Write::flush,
            JournalFileWriter::check,
        )?;
        crate::recording::sync_parent_directory(path)?;
        Ok(writer)
    }
}

impl<W: Write> Writer<W> {
    fn frame(&mut self, value: &impl Serialize) -> io::Result<()> {
        self.check()?;
        if self.stopped {
            return Err(invalid("journal already stopped"));
        }
        self.scratch.clear();
        self.scratch.extend_from_slice(&[0; 4]);
        let result = (|| {
            serde_json::to_writer(
                Limited {
                    bytes: &mut self.scratch,
                    limit: self.options.max_frame_bytes + 4,
                },
                value,
            )?;
            let length = (self.scratch.len() - 4) as u32;
            self.scratch[..4].copy_from_slice(&length.to_le_bytes());
            (self.commit)(&mut self.writer, &mut self.scratch)
        })();
        if let Err(error) = &result {
            self.failure = Some((error.kind(), error.to_string()));
        }
        result
    }

    fn append(&mut self, at: Instant, event: BorrowedEvent<'_>) -> io::Result<()> {
        // Queued reads may predate dispatch. File order stays authoritative and monotonic.
        let at = at.saturating_duration_since(self.epoch).max(self.previous);
        self.frame(&Entry { at, event })?;
        self.previous = at;
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        // Explicit stop may wait. Drain first so a full queue cannot lose the stop.
        self.flush_pending()?;
        if !self.stopped {
            self.append(Instant::now(), BorrowedEvent::Stopped)?;
            self.stopped = true;
        }
        self.flush_pending()
    }
}
impl<W: Write> Control for Writer<W> {
    fn marker(&mut self, label: &str) -> io::Result<()> {
        self.append(Instant::now(), BorrowedEvent::Marker { label })
    }
    fn check(&self) -> io::Result<()> {
        match &self.failure {
            Some((kind, message)) => Err(io::Error::new(*kind, message.clone())),
            None => (self.check_storage)(&self.writer),
        }
    }
    fn flush_pending(&mut self) -> io::Result<()> {
        let flushed = (self.flush_storage)(&mut self.writer);
        if let Err(error) = &flushed {
            if self.failure.is_none() {
                self.failure = Some((error.kind(), error.to_string()));
            }
        }
        self.check().and(flushed)
    }
}
impl<W: Write> Sink for JournalWriter<W> {
    fn event(&mut self, event: stream::Event<'_>) -> io::Result<()> {
        let mut state = self.state.borrow_mut();
        state.check()?;
        let data = match event.data {
            Data::Output(bytes) => BorrowedEvent::Output {
                bytes,
                images_pending: state.image_transfers,
            },
            Data::Images { images, .. } => BorrowedEvent::Images { images },
            Data::Input(origin, bytes) if state.options.record_input => {
                BorrowedEvent::Input { origin, bytes }
            }
            Data::Reply(bytes) if state.options.record_replies => BorrowedEvent::Reply { bytes },
            Data::Pointer(data) if state.options.record_input => BorrowedEvent::Pointer { data },
            Data::Resize(size) => BorrowedEvent::Resize {
                size: Size::from_pty(size)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
            },
            Data::Exit(status) => BorrowedEvent::Exited {
                code: status.exit_code(),
            },
            Data::Drained => BorrowedEvent::Drained,
            // Semantic reports are already represented by output and its continuation.
            _ => return Ok(()),
        };
        state.append(event.at, data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.state.borrow_mut().finish()
    }
}

struct Limited<'a> {
    bytes: &'a mut Vec<u8>,
    limit: usize,
}
impl Write for Limited<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(invalid("journal frame exceeds limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
