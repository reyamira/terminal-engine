//! Opt-in observation on the session owner thread. Events borrow the source
//! buffer for the callback only. No queue, history, or background task is added.
use crate::{Error, ProcessTermination, PtySize, Result};
use std::{
    cell::RefCell,
    fs::File,
    io::{self, Read, Seek},
    rc::{Rc, Weak},
};
use web_time::Instant;

#[cfg(feature = "recording")]
mod writer;
#[cfg(feature = "recording")]
pub use writer::JsonLines;

/// Enabling a sink exposes raw output (including any echo). Client input and
/// terminal responses require separate consent: either can contain secrets.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct Options {
    pub input: bool,
    pub replies: bool,
    /// Include byte counts written to the transport, even for redacted input.
    pub delivery: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
    /// Decoded external resources for the preceding output, after native acquisition.
    /// Only explicit image subscribers receive this data.
    Images {
        output_sequence: u64,
        images: &'a [crate::ImageTransfer],
    },
    /// Accepted by the transport, not proof the child consumed it.
    Input(InputOrigin, &'a [u8]),
    /// Structured accepted pointer input using the serialized MouseInput schema.
    /// Like raw input, this requires Options::input and never reaches output observers.
    Pointer(&'a serde_json::Value),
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

/// An independent output observer. Drop this token to stop observation.
/// It does not replace or flush the session's primary stream sink.
pub struct Subscription {
    _observer: Rc<RefCell<Observer>>,
}

struct Observer {
    // The subscription owns the sink, so dropping it releases captured output immediately.
    sequence: u64,
    output_sequence: u64,
    images: bool,
    sink: Box<dyn FnMut(Event<'_>)>,
}

#[derive(Default)]
pub(crate) struct Capture {
    sink: Option<Box<dyn Sink>>,
    options: Options,
    sequence: u64,
    images: bool,
    output_sequence: u64,
    drained: bool,
    error: Option<Error>,
    observers: Vec<Weak<RefCell<Observer>>>,
}

impl Capture {
    pub(crate) fn start(&mut self, options: Options, sink: impl Sink + 'static) -> Result<()> {
        self.start_with_images(options, sink, false)
    }

    pub(crate) fn start_with_images(
        &mut self,
        options: Options,
        sink: impl Sink + 'static,
        images: bool,
    ) -> Result<()> {
        self.check()?;
        if self.sink.is_some() {
            return Err("a stream sink is already installed".into());
        }
        self.sink = Some(Box::new(sink));
        self.options = options;
        self.sequence = 0;
        self.images = images;
        self.output_sequence = 0;
        self.drained = false;
        Ok(())
    }

    pub(crate) fn observe(&mut self, sink: impl FnMut(Event<'_>) + 'static) -> Subscription {
        self.observe_with_images(sink, false)
    }

    pub(crate) fn observe_with_images(
        &mut self,
        sink: impl FnMut(Event<'_>) + 'static,
        images: bool,
    ) -> Subscription {
        self.observers
            .retain(|observer| observer.strong_count() != 0);
        let observer = Rc::new(RefCell::new(Observer {
            sequence: 0,
            output_sequence: 0,
            images,
            sink: Box::new(sink),
        }));
        self.observers.push(Rc::downgrade(&observer));
        Subscription {
            _observer: observer,
        }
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
            || self
                .observers
                .iter()
                .any(|observer| observer.strong_count() != 0)
    }

    pub(crate) fn primary_active(&self) -> bool {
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
        if self.sink.is_none() && self.observers.is_empty() {
            return;
        }
        let at = at.unwrap_or_else(Instant::now);
        // Independent observers never receive input, replies, or delivery evidence,
        // even when the application's primary sink explicitly captures them.
        if !matches!(
            data,
            Data::Input(..) | Data::Reply(..) | Data::Delivered(..) | Data::Pointer(..)
        ) {
            self.observers
                .retain(|observer| observer.strong_count() != 0);
            for observer in &self.observers {
                let Some(observer) = observer.upgrade() else {
                    continue;
                };
                let mut observer = observer.borrow_mut();
                let data = match data {
                    Data::Images { images, .. } if observer.images => Data::Images {
                        output_sequence: observer.output_sequence,
                        images,
                    },
                    Data::Images { .. } => continue,
                    data => data,
                };
                if let Some(sequence) = observer.sequence.checked_add(1) {
                    observer.sequence = sequence;
                    if matches!(data, Data::Output(_)) {
                        observer.output_sequence = sequence;
                    }
                    (observer.sink)(Event { sequence, at, data });
                }
            }
        }
        let data = match data {
            Data::Images { images, .. } if self.images => Data::Images {
                output_sequence: self.output_sequence,
                images,
            },
            Data::Images { .. } => return,
            data => data,
        };
        let Some(sink) = &mut self.sink else { return };
        let Some(sequence) = self.sequence.checked_add(1) else {
            self.fail(io::Error::other("stream sequence exhausted"));
            return;
        };
        self.sequence = sequence;
        if matches!(data, Data::Output(_)) {
            self.output_sequence = sequence;
        }
        if let Err(error) = sink.event(Event { sequence, at, data }) {
            self.fail(error);
        }
    }

    pub(crate) fn output(&mut self, at: Instant, bytes: &[u8]) {
        self.emit(Data::Output(bytes), Some(at));
    }

    pub(crate) fn captures_images(&self) -> bool {
        (self.images && self.sink.is_some())
            || self.observers.iter().any(|observer| {
                observer
                    .upgrade()
                    .is_some_and(|observer| observer.borrow().images)
            })
    }

    pub(crate) fn images(&mut self, images: &[crate::ImageTransfer]) {
        if self.captures_images() {
            self.emit(
                Data::Images {
                    output_sequence: 0,
                    images,
                },
                None,
            );
        }
    }

    pub(crate) fn semantic(&mut self, kind: &'static str, data: &serde_json::Value) {
        self.emit(Data::Semantic { kind, data }, None);
    }

    #[cfg(feature = "pty")]
    pub(crate) fn tracks_delivery(&self) -> bool {
        self.options.delivery && self.sink.is_some()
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

    pub(crate) fn captures_input(&self) -> bool {
        self.options.input && self.sink.is_some()
    }

    pub(crate) fn pointer(&mut self, data: &serde_json::Value) {
        if self.captures_input() {
            self.emit(Data::Pointer(data), None);
        }
    }

    #[cfg(feature = "pty")]
    pub(crate) fn records_input(&self) -> bool {
        self.options.input && self.sink.is_some()
    }

    pub(crate) fn batch(&mut self, origin: InputOrigin, batch: &mut File) {
        if !self.options.input || self.sink.is_none() {
            return;
        }
        if let Err(error) = batch.rewind() {
            self.fail(error);
            return;
        }
        let mut buffer = [0; 8192];
        while self.sink.is_some() {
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
