//! Host transports and owned-PTY scheduling.
//!
//! With `shared-io`, owned PTYs use adaptive Mio shards by default.
//! Backend selection applies only to synchronous spawns on the calling thread.

#[cfg(feature = "pty")]
pub(crate) mod pty;
#[cfg(feature = "pty")]
pub mod remote;
#[cfg(feature = "pty")]
pub use pty::process::{NativePty, NativePtyWake};
pub mod stream;

use crate::{Result, termination::ProcessTermination};
#[cfg(feature = "pty")]
use std::sync::{
    Arc,
    atomic::{AtomicI32, Ordering},
};
use std::{
    cell::{Cell, RefCell},
    io::{self, Read, Write},
};

/// Grid dimensions and total physical pixels, validated before any PTY operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtySize {
    pub columns: u16,
    pub rows: u16,
    pub width: u16,
    pub height: u16,
}

impl PtySize {
    pub(crate) fn new(columns: u32, rows: u32, cell_width: u32, cell_height: u32) -> Result<Self> {
        crate::validate_size(columns, rows, cell_width, cell_height)?;
        Ok(Self {
            columns: columns as u16,
            rows: rows as u16,
            width: (columns * cell_width) as u16,
            height: (rows * cell_height) as u16,
        })
    }
}

/// An already-running transport owned by the embedding application.
/// Writes include both user input and terminal replies, in order. Queue writes
/// without waiting for the terminal to consume further output. A failed write
/// can have delivered a prefix, so callers must not blindly retry input.
///
/// The host reads output and calls [`crate::Session::feed`] on the session owner
/// thread. The engine does not read from this transport or run a host event loop.
/// Implement `Write` as queue admission, not as a wait for the remote program.
///
/// ```
/// use std::{io::{self, Write}, sync::mpsc};
/// use terminal_engine::{HostTransport, PtySize, Session, SessionOptions};
///
/// enum Request {
///     Write(Vec<u8>),
///     Resize(PtySize),
/// }
/// struct QueuedTransport(mpsc::Sender<Request>);
/// impl Write for QueuedTransport {
///     fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
///         self.0.send(Request::Write(bytes.to_vec()))
///             .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
///         Ok(bytes.len())
///     }
///     fn flush(&mut self) -> io::Result<()> { Ok(()) }
/// }
/// impl HostTransport for QueuedTransport {
///     fn resize(&mut self, size: PtySize) -> io::Result<()> {
///         self.0.send(Request::Resize(size))
///             .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
///     }
/// }
///
/// let (outbound, requests) = mpsc::channel();
/// let mut session = Session::attach(SessionOptions::default(), QueuedTransport(outbound))?;
/// // The host forwards queued requests to its transport worker.
/// // The host feeds inbound bytes on this owner thread.
/// session.feed(b"ready\r\n")?;
/// assert!(session.send_tracked(b"help\r")?.is_none());
/// // `None` means this host transport has no engine delivery accounting.
/// # drop(requests);
/// # Ok::<(), terminal_engine::Error>(())
/// ```
pub trait HostTransport: Write {
    fn resize(&mut self, size: PtySize) -> io::Result<()>;
}

/// Scheduling for newly spawned owned PTYs.
#[cfg(feature = "shared-io")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// One I/O worker and one supervisor per session.
    Dedicated,
    /// Persistent kernel readiness with direct per-shard service.
    Sharded,
}

#[cfg(feature = "shared-io")]
thread_local! {
    static BACKEND: Cell<Backend> = const { Cell::new(Backend::Sharded) };
    static SHARD_LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
}

#[cfg(feature = "shared-io")]
pub(crate) fn current() -> Backend {
    BACKEND.get()
}

/// Select a backend for synchronous spawns within `f`, including nested scopes.
/// Existing sessions retain their transport.
#[cfg(feature = "shared-io")]
pub fn with_backend<T>(backend: Backend, f: impl FnOnce() -> T) -> T {
    BACKEND.with(|cell| with_value(cell, backend, f))
}

/// Override adaptive shard placement for synchronous spawns within `f`.
/// The limit must be 1..=64. Existing PTYs do not change owners.
#[cfg(feature = "shared-io")]
pub fn with_shard_limit<T>(limit: usize, f: impl FnOnce() -> T) -> T {
    assert!((1..=64).contains(&limit), "shard limit must be 1..=64");
    SHARD_LIMIT.with(|cell| with_value(cell, Some(limit), f))
}

#[cfg(feature = "shared-io")]
pub(crate) fn shard_limit(active: usize) -> usize {
    SHARD_LIMIT.get().unwrap_or_else(|| {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        // Two workers served 32 PTYs best in the release sweep. Beyond four,
        // extra workers cost CPU without a consistent latency gain.
        active.div_ceil(16).clamp(1, cpus.min(4))
    })
}

#[cfg(feature = "shared-io")]
fn with_value<T: Copy, R>(cell: &Cell<T>, value: T, f: impl FnOnce() -> R) -> R {
    struct Restore<'a, T: Copy>(&'a Cell<T>, T);
    impl<T: Copy> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }
    let _restore = Restore(cell, cell.replace(value));
    f()
}

#[cfg(feature = "pty")]
pub(crate) fn input_error(error: io::Error) -> crate::Error {
    if error.kind() == io::ErrorKind::WouldBlock {
        crate::Error::new(crate::ErrorKind::LimitExceeded, error.to_string())
    } else {
        error.into()
    }
}

/// All input paths (including native callbacks) share the same liveness check.
pub(crate) enum Outbound {
    #[cfg(feature = "pty")]
    Owned(pty::Input, Arc<AtomicI32>),
    Attached {
        host: RefCell<Box<dyn HostTransport>>,
        exit: Cell<Option<ProcessTermination>>,
    },
    Replay,
}

impl Outbound {
    pub fn termination(&self) -> Option<ProcessTermination> {
        match self {
            #[cfg(feature = "pty")]
            Self::Owned(_, exit) => ProcessTermination::decode(exit.load(Ordering::Acquire)),
            Self::Attached { exit, .. } => exit.get(),
            Self::Replay => None,
        }
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.termination().map(ProcessTermination::exit_code)
    }

    pub fn live(&self) -> Result<&Self> {
        if matches!(self, Self::Replay) {
            return Err("replay session has no PTY input transport".into());
        }
        if self.exit_code().is_some() {
            return Err("shell has exited".into());
        }
        Ok(self)
    }

    pub fn submit(&self, bytes: &[u8]) -> Result<()> {
        self.submit_tracked(bytes).map(|_| ())
    }

    pub fn submit_tracked(&self, bytes: &[u8]) -> Result<Option<(u64, u64)>> {
        match self.live()? {
            #[cfg(feature = "pty")]
            Self::Owned(input, _) => input.submit_receipt(bytes).map(Some).map_err(input_error),
            Self::Attached { host, .. } => {
                let mut writer = host.borrow_mut();
                writer
                    .write_all(bytes)
                    .and_then(|()| writer.flush())
                    .map(|()| None)
                    .map_err(crate::Error::from)
            }
            Self::Replay => unreachable!(),
        }
    }

    pub fn submit_reader(&self, reader: &mut impl Read) -> Result<()> {
        match self.live()? {
            #[cfg(feature = "pty")]
            Self::Owned(input, _) => input.submit_reader(reader).map_err(input_error),
            Self::Attached { host, .. } => {
                let mut writer = host.borrow_mut();
                io::copy(reader, &mut *writer)
                    .and_then(|_| writer.flush())
                    .map_err(crate::Error::from)
            }
            Self::Replay => unreachable!(),
        }
    }

    /// Automatic reports from retained output have no recipient after exit.
    /// Explicit paste/input, by contrast, must report non-delivery.
    /// Returns true only when the transport accepted the bytes.
    pub fn report(&self, bytes: &[u8]) -> Result<bool> {
        if matches!(self, Self::Replay) || self.exit_code().is_some() {
            return Ok(false);
        }
        match self.submit(bytes) {
            #[cfg(feature = "pty")]
            Err(error)
                if error.kind() == crate::ErrorKind::Io(io::ErrorKind::BrokenPipe)
                    && matches!(self, Self::Owned(input, _) if input.is_closed()) =>
            {
                Ok(false)
            }
            Err(_) if self.exit_code().is_some() => Ok(false),
            result => result.map(|()| true),
        }
    }
}
