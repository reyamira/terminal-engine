#[cfg(feature = "pty")]
use crate::pty;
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

/// An already-running transport owned by the embedding application.
/// Writes include both user input and terminal replies, in order. Queue writes
/// without waiting for the terminal to consume further output. A failed write
/// can have delivered a prefix, so callers must not blindly retry input.
pub trait HostTransport: Write {
    fn resize(&mut self, size: PtySize) -> io::Result<()>;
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
        match self.live()? {
            #[cfg(feature = "pty")]
            Self::Owned(input, _) => input
                .submit(bytes)
                .map_err(crate::session::transport::input_error),
            Self::Attached { host, .. } => {
                let mut writer = host.borrow_mut();
                writer
                    .write_all(bytes)
                    .and_then(|()| writer.flush())
                    .map_err(crate::Error::from)
            }
            Self::Replay => unreachable!(),
        }
    }

    pub fn submit_reader(&self, reader: &mut impl Read) -> Result<()> {
        match self.live()? {
            #[cfg(feature = "pty")]
            Self::Owned(input, _) => input
                .submit_reader(reader)
                .map_err(crate::session::transport::input_error),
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
            Err(_) if self.exit_code().is_some() => Ok(false),
            result => result.map(|()| true),
        }
    }
}
