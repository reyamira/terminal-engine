//! Opt-in observation on the session owner thread. Events borrow the source
//! buffer for the callback only. No queue, history, or background task is added.
use crate::{Error, ProcessTermination, PtySize, Result};
use std::{
    fs::File,
    io::{self, Read, Seek},
    time::Instant,
};

#[cfg(feature = "recording")]
mod writer;
#[cfg(feature = "recording")]
pub use writer::JsonLines;

/// Enabling a sink exposes raw output (including any echo). Client input and
/// terminal responses require separate consent: either can contain secrets.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub input: bool,
    pub replies: bool,
    /// Include byte counts written to the transport, even for redacted input.
    pub delivery: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputOrigin {
    Raw,
    Keyboard,
    Mouse,
    Focus,
    Paste,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event<'a> {
    /// Starts at one for each installed sink. Authoritative even if an output
    /// read predates an earlier event in dispatch order.
    pub sequence: u64,
    pub at: Instant,
    pub data: Data<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Data<'a> {
    /// Raw read, before parsing and any replies it triggers.
    Output(&'a [u8]),
    /// Accepted by the transport, not proof the child consumed it.
    Input(InputOrigin, &'a [u8]),
    /// Shell integration report, redacted according to SemanticCapture.
    Semantic {
        kind: &'static str,
        data: &'a serde_json::Value,
    },
    /// Bytes written since the last notification, not a child acknowledgement.
    Delivered(u64),
    /// Automatic or host-managed response accepted by the transport.
    Reply(&'a [u8]),
    Resize(PtySize),
    Exit(ProcessTermination),
    /// EOF and no outstanding output. May precede or follow process exit.
    Drained,
}

/// Called synchronously. Avoid blocking or re-entering the session. A failed
/// sink stops receiving events and its error reaches the owner. Never retry
/// input on that basis: the transport may already have accepted it.
pub trait Sink {
    fn event(&mut self, event: Event<'_>) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<F: FnMut(Event<'_>) -> io::Result<()>> Sink for F {
    fn event(&mut self, event: Event<'_>) -> io::Result<()> {
        self(event)
    }
}

#[derive(Default)]
pub(crate) struct Capture {
    sink: Option<Box<dyn Sink>>,
    options: Options,
    sequence: u64,
    drained: bool,
    error: Option<Error>,
}

impl Capture {
    pub(crate) fn start(&mut self, options: Options, sink: impl Sink + 'static) -> Result<()> {
        self.check()?;
        if self.active() {
            return Err("a stream sink is already installed".into());
        }
        *self = Self {
            sink: Some(Box::new(sink)),
            options,
            ..Default::default()
        };
        Ok(())
    }

    pub(crate) fn stop(&mut self) -> Result<()> {
        self.check()?;
        if let Some(mut sink) = self.sink.take() {
            sink.flush()?;
        }
        Ok(())
    }

    pub(crate) fn active(&self) -> bool {
        self.sink.is_some()
    }

    pub(crate) fn check(&mut self) -> Result<()> {
        self.error.take().map_or(Ok(()), Err)
    }

    pub(crate) fn fail(&mut self, error: io::Error) {
        self.sink = None;
        self.error = Some(Error::new(
            crate::ErrorKind::Io(error.kind()),
            format!("stream capture failed: {error}"),
        ));
    }

    fn emit(&mut self, data: Data<'_>, at: Option<Instant>) {
        let Some(sink) = &mut self.sink else { return };
        let Some(sequence) = self.sequence.checked_add(1) else {
            self.fail(io::Error::other("stream sequence exhausted"));
            return;
        };
        self.sequence = sequence;
        if let Err(error) = sink.event(Event {
            sequence,
            at: at.unwrap_or_else(Instant::now),
            data,
        }) {
            self.fail(error);
        }
    }

    pub(crate) fn output(&mut self, at: Instant, bytes: &[u8]) {
        self.emit(Data::Output(bytes), Some(at));
    }

    pub(crate) fn semantic(&mut self, kind: &'static str, data: &serde_json::Value) {
        self.emit(Data::Semantic { kind, data }, None);
    }

    #[cfg(feature = "pty")]
    pub(crate) fn tracks_delivery(&self) -> bool {
        self.options.delivery && self.active()
    }

    pub(crate) fn delivered(&mut self, count: u64) {
        if self.options.delivery && count != 0 {
            self.emit(Data::Delivered(count), None);
        }
    }

    pub(crate) fn input(&mut self, origin: InputOrigin, bytes: &[u8]) {
        if self.options.input && !bytes.is_empty() {
            self.emit(Data::Input(origin, bytes), None);
        }
    }

    #[cfg(feature = "pty")]
    pub(crate) fn records_input(&self) -> bool {
        self.options.input && self.active()
    }

    pub(crate) fn batch(&mut self, origin: InputOrigin, batch: &mut File) {
        if !self.options.input || !self.active() {
            return;
        }
        if let Err(error) = batch.rewind() {
            self.fail(error);
            return;
        }
        let mut buffer = [0; 8192];
        while self.active() {
            match batch.read(&mut buffer) {
                Ok(0) => return,
                Ok(n) => self.input(origin, &buffer[..n]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => self.fail(error),
            }
        }
    }

    pub(crate) fn reply(&mut self, bytes: &[u8]) {
        if self.options.replies && !bytes.is_empty() {
            self.emit(Data::Reply(bytes), None);
        }
    }
    pub(crate) fn resize(&mut self, size: PtySize) {
        self.emit(Data::Resize(size), None);
    }
    pub(crate) fn exit(&mut self, status: ProcessTermination) {
        self.emit(Data::Exit(status), None);
    }
    pub(crate) fn drained(&mut self) {
        if !self.drained {
            self.drained = true;
            self.emit(Data::Drained, None);
        }
    }
}
