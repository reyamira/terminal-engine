use crate::{
    Event as IntelligenceEvent, Intelligence, IntelligenceSource, Result,
    model::{ClipboardProvider, EventBatch, SessionEvent, SessionOptions},
};
use libghostty_vt::{Terminal, effect::ClipboardMime};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs::File,
    io::{BufReader, BufWriter, Seek, SeekFrom, Write},
    rc::Rc,
};

// Callbacks run synchronously on the session thread. No VT mutation occurs in callbacks.
pub struct Effects {
    // Ghostty dispatches ST at ESC. Extension reports require the following '\\'.
    pub(super) pending_extension: Vec<u8>,
    events: VecDeque<SessionEvent>,
    event_file: Option<BufWriter<File>>,
    retention: Option<usize>,
    sequence: u64,
    storage_error: Option<String>,
    // Current-state invalidations coalesce. They never write to the mandatory event file.
    latest_change: Option<(u64, IntelligenceSource)>,
    event_read_sequence: u64,
    event_read_offset: u64,
    pub clipboard_read: bool,
    pub clipboard_write: bool,
    pub clipboard_provider: Option<Box<dyn ClipboardProvider>>,
    pub cwd_changed: Option<Option<String>>,
    pub reply_error: Option<String>,
    pub explicit_paste: bool,
    pub intelligence: Intelligence,
    pub output_marks: crate::session::commands::OutputMarks,
    #[cfg(feature = "recording")]
    pub recording: Option<Box<crate::SessionRecorder>>,
    #[cfg(feature = "automation")]
    pub prompt_revision: u64,
    #[cfg(feature = "automation")]
    pub prompt_start_revision: u64,
    #[cfg(feature = "pty")]
    pub resume: Option<ResumeReports>,
}

#[cfg(feature = "pty")]
pub(crate) struct ResumeReports {
    pub handler: Box<dyn crate::ResumeHandler>,
    pub source: crate::pty::ResumeSource,
}

impl Effects {
    pub fn new(options: &SessionOptions) -> Result<Self> {
        Ok(Self {
            pending_extension: Vec::new(),
            events: VecDeque::new(),
            event_file: if options.event_retention.is_none() {
                Some(BufWriter::new(
                    crate::session::temporary_file().map_err(|error| error.to_string())?,
                ))
            } else {
                None
            },
            retention: options.event_retention,
            sequence: 0,
            storage_error: None,
            latest_change: None,
            event_read_sequence: 0,
            event_read_offset: 0,
            clipboard_read: options.clipboard_read,
            clipboard_write: options.clipboard_write,
            clipboard_provider: None,
            cwd_changed: None,
            reply_error: None,
            explicit_paste: false,
            intelligence: Intelligence::default(),
            output_marks: Default::default(),
            #[cfg(feature = "recording")]
            recording: None,
            #[cfg(feature = "automation")]
            prompt_revision: 0,
            #[cfg(feature = "automation")]
            prompt_start_revision: 0,
            #[cfg(feature = "pty")]
            resume: None,
        })
    }

    pub(super) fn extension(&mut self, content: &[u8]) {
        if let Some(body) = content.strip_prefix(b"3008;") {
            self.apply_intelligence(IntelligenceEvent::Context(body));
        } else if let Some(body) = content.strip_prefix(b"26;") {
            self.apply_intelligence(IntelligenceEvent::Agent(body));
        } else {
            #[cfg(feature = "pty")]
            if let Some(resume) = &mut self.resume {
                if let Some(body) = content.strip_prefix(b"7577;") {
                    resume.source.report(resume.handler.as_mut(), 7577, body);
                } else if let Some(body) = content.strip_prefix(b"88;") {
                    resume.source.report(resume.handler.as_mut(), 88, body);
                }
            }
        }
    }

    pub fn apply_intelligence(&mut self, event: IntelligenceEvent<'_>) {
        let source = event.source();
        if !self.intelligence.apply(event) {
            return;
        }
        if let Some(sequence) = self.sequence.checked_add(1) {
            self.sequence = sequence;
            self.latest_change = Some((sequence, source));
        }
    }

    pub fn push(&mut self, kind: &'static str, data: Value) {
        if self.storage_error.is_some() {
            return;
        }
        let Some(sequence) = self.sequence.checked_add(1) else {
            self.storage_error = Some("event sequence overflow".into());
            return;
        };
        let event = SessionEvent {
            sequence,
            kind: kind.into(),
            data,
        };
        if let Some(file) = self.event_file.as_mut() {
            let result = (|| {
                file.seek(SeekFrom::End(0))
                    .map_err(|error| error.to_string())?;
                serde_json::to_writer(&mut *file, &event).map_err(|error| error.to_string())?;
                file.write_all(b"\n")
                    .and_then(|_| file.flush())
                    .map_err(|error| error.to_string())
            })();
            if let Err(error) = result {
                self.storage_error = Some(error);
                return;
            }
        } else if let Some(limit) = self.retention {
            if limit != 0 {
                if self.events.len() == limit {
                    self.events.pop_front();
                }
                if let Err(error) = self.events.try_reserve(1) {
                    self.storage_error = Some(error.to_string());
                    return;
                }
                self.events.push_back(event);
            }
        }
        self.sequence = sequence;
    }

    pub fn events(&mut self, after: u64) -> Result<EventBatch> {
        if let Some(error) = &self.storage_error {
            return Err(error.clone());
        }
        let mut events = Vec::new();
        let oldest = if let Some(file) = self.event_file.as_mut() {
            let start = if after >= self.event_read_sequence {
                self.event_read_offset
            } else {
                0
            };
            file.seek(SeekFrom::Start(start))
                .map_err(|error| error.to_string())?;
            let mut reader = BufReader::new(file.get_mut());
            for event in
                serde_json::Deserializer::from_reader(&mut reader).into_iter::<SessionEvent>()
            {
                let event = event.map_err(|error| error.to_string())?;
                if event.sequence > after {
                    events.try_reserve(1).map_err(|error| error.to_string())?;
                    events.push(event);
                }
            }
            self.event_read_offset = reader
                .stream_position()
                .map_err(|error| error.to_string())?;
            self.event_read_sequence = self.sequence;
            1
        } else {
            let limit = self.retention.expect("memory-backed event retention");
            let oldest = self.sequence.saturating_sub(limit as u64).saturating_add(1);
            events
                .try_reserve(self.events.len())
                .map_err(|error| error.to_string())?;
            events.extend(
                self.events
                    .iter()
                    .filter(|event| event.sequence > after && event.sequence >= oldest)
                    .cloned(),
            );
            oldest
        };
        if let Some((sequence, source)) = self
            .latest_change
            .filter(|(seq, _)| *seq > after && *seq >= oldest)
        {
            let index = events.partition_point(|event| event.sequence < sequence);
            events.try_reserve(1).map_err(|error| error.to_string())?;
            events.insert(
                index,
                SessionEvent {
                    sequence,
                    kind: "intelligence_changed".into(),
                    data: json!({"revision":self.intelligence.revision(), "source":source}),
                },
            );
        }
        Ok(EventBatch {
            events,
            next_sequence: self.sequence,
            oldest_sequence: oldest,
            gap: after.saturating_add(1) < oldest,
        })
    }

    pub fn check_error(&self) -> Result<()> {
        match &self.storage_error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
}

/// Scope explicit paste output separately from automatic native replies.
/// Native paste invokes the reader and all output callbacks synchronously.
pub fn paste(
    terminal: &mut Terminal<'static, 'static>,
    effects: &Rc<RefCell<Effects>>,
    reader: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
) -> Result<()> {
    effects.borrow_mut().explicit_paste = true;
    let result = terminal
        .paste(
            libghostty_vt::paste::Options::new()
                .with_source(libghostty_vt::paste::Source::Text)
                .with_allow_unsafe(true),
            &[ClipboardMime::new(b"text/plain;charset=utf-8")],
            |_, writer| reader(writer),
        )
        .map_err(|error| error.to_string());
    effects.borrow_mut().explicit_paste = false;
    result?;
    match effects.borrow_mut().reply_error.take() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Ghostty owns framing and cancellation. Stop at the exact native boundary
/// so a split ST cannot publish a report early or reorder it past another OSC.
pub fn write(
    terminal: &mut Terminal<'_, '_>,
    effects: &RefCell<Effects>,
    mut bytes: &[u8],
) -> Result<()> {
    use libghostty_vt::terminal::Boundary;
    while let Some(first) = bytes.first() {
        {
            let mut state = effects.borrow_mut();
            if !state.pending_extension.is_empty() {
                let mut pending = std::mem::take(&mut state.pending_extension);
                if *first == b'\\' {
                    state.extension(&pending);
                }
                pending.clear();
                state.pending_extension = pending;
            }
        }
        let Some(stop) = terminal
            .vt_write_until(bytes, Boundary::OSC_END)
            .map_err(|error| error.to_string())?
        else {
            break;
        };
        bytes = &bytes[stop.consumed..];
    }
    Ok(())
}
