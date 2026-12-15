//! Session event capture and process-free playback.
//!
//! Input capture is disabled unless the caller explicitly enables it.

mod asciicast;
mod playback;

pub use asciicast::{AsciicastExportOptions, AsciicastImportOptions, AsciicastVersion};
pub use playback::Playback;

use crate::{PtySize, Result, validate_size};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Controls data capture. Checkpoints contain complete native VT state.
#[derive(Clone, Debug)]
pub struct Options {
    /// May contain passwords or other secrets. Disabled by default.
    pub record_input: bool,
    /// Minimum event-time interval between checkpoints. Zero checkpoints every mutation.
    pub checkpoint_interval: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            record_input: false,
            checkpoint_interval: Duration::from_secs(5),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub columns: u32,
    pub rows: u32,
    pub cell_width: u32,
    pub cell_height: u32,
}

impl Size {
    fn from_pty(size: PtySize) -> Result<Self> {
        let columns = u32::from(size.columns);
        let rows = u32::from(size.rows);
        if columns == 0
            || rows == 0
            || u32::from(size.width) % columns != 0
            || u32::from(size.height) % rows != 0
        {
            return Err(crate::Error::data(
                "recording size must have positive whole-cell dimensions",
            ));
        }
        let size = Self {
            columns,
            rows,
            cell_width: u32::from(size.width) / columns,
            cell_height: u32::from(size.height) / rows,
        };
        size.validate()?;
        Ok(size)
    }

    fn validate(self) -> Result<()> {
        validate_size(self.columns, self.rows, self.cell_width, self.cell_height)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Started,
    Output { bytes: Vec<u8> },
    Input { bytes: Vec<u8> },
    Resize { size: Size },
    Exited { code: i32 },
    Stopped,
    Marker { label: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedEvent {
    /// Monotonic time since recording began, independent of wall-clock changes.
    pub at: Duration,
    pub kind: Event,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checkpoint {
    at: Duration,
    /// Index of the first event not yet reflected in this snapshot.
    event_index: usize,
    snapshot: Vec<u8>,
    exit_code: Option<i32>,
}

impl Checkpoint {
    pub fn position(&self) -> Duration {
        self.at
    }
    pub fn event_index(&self) -> usize {
        self.event_index
    }
    pub fn snapshot(&self) -> &[u8] {
        &self.snapshot
    }
}

/// Lossless native recording. Native snapshots retain their own version contract.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Recording {
    version: u32,
    size: Size,
    /// Native snapshots omit the viewport position. None follows the active area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial_viewport_row: Option<usize>,
    events: Vec<RecordedEvent>,
    checkpoints: Vec<Checkpoint>,
}

impl Recording {
    pub fn initial_size(&self) -> Size {
        self.size
    }
    pub fn events(&self) -> &[RecordedEvent] {
        &self.events
    }
    pub fn checkpoints(&self) -> &[Checkpoint] {
        &self.checkpoints
    }
    pub fn duration(&self) -> Duration {
        self.events.last().map_or(Duration::ZERO, |event| event.at)
    }

    pub fn to_json(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(crate::Error::from)
    }

    /// Read a native recording from a trusted source. Playback decodes native snapshots.
    /// Use standard asciicast import for untrusted interchange files.
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        let recording: Self = serde_json::from_slice(bytes)?;
        recording.validate()?;
        Ok(recording)
    }

    fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err(crate::Error::data("unsupported native recording version"));
        }
        self.size.validate()?;
        if !matches!(
            self.events.first(),
            Some(RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Started
            })
        ) {
            return Err(crate::Error::data("recording must start at time zero"));
        }
        if !matches!(
            self.events.last().map(|event| &event.kind),
            Some(Event::Stopped)
        ) {
            return Err(crate::Error::data("recording must end with a stop event"));
        }
        let mut previous = Duration::ZERO;
        for (index, event) in self.events.iter().enumerate() {
            if event.at < previous {
                return Err(crate::Error::data(
                    "recording event times must be monotonic",
                ));
            }
            match &event.kind {
                Event::Resize { size } => size.validate()?,
                Event::Started if index != 0 => {
                    return Err(crate::Error::data("duplicate recording start"));
                }
                Event::Stopped if index + 1 != self.events.len() => {
                    return Err(crate::Error::data("events follow recording stop"));
                }
                _ => {}
            }
            previous = event.at;
        }
        let Some(first) = self.checkpoints.first() else {
            return Err(crate::Error::data(
                "recording requires an initial native checkpoint",
            ));
        };
        if first.at != Duration::ZERO || first.event_index != 1 || first.exit_code.is_some() {
            return Err(crate::Error::data("invalid initial recording checkpoint"));
        }
        let mut previous_index = 1;
        let mut previous_time = Duration::ZERO;
        let mut exit_code = None;
        let mut scanned = 0;
        for checkpoint in &self.checkpoints {
            if checkpoint.snapshot.is_empty()
                || checkpoint.event_index < previous_index
                || checkpoint.event_index > self.events.len()
                || checkpoint.at < previous_time
                || checkpoint.at != self.events[checkpoint.event_index - 1].at
            {
                return Err(crate::Error::data("invalid recording checkpoint boundary"));
            }
            for event in &self.events[scanned..checkpoint.event_index] {
                if let Event::Exited { code } = event.kind {
                    exit_code = Some(code);
                }
            }
            if checkpoint.exit_code != exit_code {
                return Err(crate::Error::data(
                    "recording checkpoint exit status does not match events",
                ));
            }
            scanned = checkpoint.event_index;
            previous_index = checkpoint.event_index;
            previous_time = checkpoint.at;
        }
        Ok(())
    }
}

/// Session hooks call this only after the corresponding operation succeeds.
/// Terminal replies must never pass through `input`.
pub(crate) struct SessionRecorder {
    started: Instant,
    options: Options,
    recording: Recording,
    exit_code: Option<i32>,
}

impl SessionRecorder {
    pub fn new(
        initial_snapshot: Vec<u8>,
        size: PtySize,
        options: Options,
        initial_viewport_row: Option<usize>,
    ) -> Result<Self> {
        if initial_snapshot.is_empty() {
            return Err(crate::Error::data(
                "recording requires a nonempty native snapshot",
            ));
        }
        let size = Size::from_pty(size)?;
        Ok(Self {
            started: Instant::now(),
            options,
            exit_code: None,
            recording: Recording {
                version: 1,
                size,
                initial_viewport_row,
                events: vec![RecordedEvent {
                    at: Duration::ZERO,
                    kind: Event::Started,
                }],
                checkpoints: vec![Checkpoint {
                    at: Duration::ZERO,
                    event_index: 1,
                    snapshot: initial_snapshot,
                    exit_code: None,
                }],
            },
        })
    }

    pub fn records_input(&self) -> bool {
        self.options.record_input
    }

    /// Retained event/checkpoint buffers, excluding the recorder's own allocation.
    pub(crate) fn heap_capacity_bytes(&self) -> usize {
        let mut bytes = self
            .recording
            .events
            .capacity()
            .saturating_mul(std::mem::size_of::<RecordedEvent>())
            .saturating_add(
                self.recording
                    .checkpoints
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Checkpoint>()),
            );
        for event in &self.recording.events {
            let capacity = match &event.kind {
                Event::Output { bytes } | Event::Input { bytes } => bytes.capacity(),
                Event::Marker { label } => label.capacity(),
                _ => 0,
            };
            bytes = bytes.saturating_add(capacity);
        }
        for checkpoint in &self.recording.checkpoints {
            bytes = bytes.saturating_add(checkpoint.snapshot.capacity());
        }
        bytes
    }

    pub fn output(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.push(Event::Output {
                bytes: bytes.to_vec(),
            });
        }
    }

    pub fn input(&mut self, bytes: &[u8]) {
        if self.records_input() && !bytes.is_empty() {
            self.push(Event::Input {
                bytes: bytes.to_vec(),
            });
        }
    }

    pub fn resize(&mut self, size: PtySize) {
        // Session has already validated the native and transport geometry.
        let size = Size {
            columns: u32::from(size.columns),
            rows: u32::from(size.rows),
            cell_width: u32::from(size.width) / u32::from(size.columns),
            cell_height: u32::from(size.height) / u32::from(size.rows),
        };
        self.push(Event::Resize { size });
    }

    pub fn exited(&mut self, code: i32) {
        if self.exit_code.is_none() {
            self.exit_code = Some(code);
            self.push(Event::Exited { code });
        }
    }

    pub fn checkpoint_due(&self) -> bool {
        let previous = self.recording.checkpoints.last().unwrap();
        self.recording.events.len() > previous.event_index
            && self.recording.duration().saturating_sub(previous.at)
                >= self.options.checkpoint_interval
    }

    /// The snapshot must reflect all events submitted so far, on the session thread.
    pub fn checkpoint(&mut self, snapshot: Vec<u8>) {
        self.recording.checkpoints.push(Checkpoint {
            at: self.recording.duration(),
            event_index: self.recording.events.len(),
            snapshot,
            exit_code: self.exit_code,
        });
    }

    pub fn finish(mut self) -> Recording {
        self.push(Event::Stopped);
        self.recording
    }

    fn push(&mut self, kind: Event) {
        self.recording.events.push(RecordedEvent {
            at: self.started.elapsed(),
            kind,
        });
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod memory_tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn retained_capacity_includes_spare_payload_and_checkpoint_storage() {
        let mut snapshot = Vec::with_capacity(512);
        let snapshot_capacity = snapshot.capacity();
        snapshot.push(1);
        let mut recorder = SessionRecorder::new(
            snapshot,
            PtySize {
                columns: 8,
                rows: 2,
                width: 64,
                height: 32,
            },
            Options::default(),
            None,
        )
        .unwrap();
        let output = Vec::with_capacity(128);
        let input = Vec::with_capacity(256);
        let marker = String::with_capacity(64);
        let payload_capacity = output.capacity() + input.capacity() + marker.capacity();
        recorder.push(Event::Output { bytes: output });
        recorder.push(Event::Input { bytes: input });
        recorder.push(Event::Marker { label: marker });
        recorder.recording.events.reserve(16);
        recorder.recording.checkpoints.reserve(4);
        let storage_capacity = recorder.recording.events.capacity() * size_of::<RecordedEvent>()
            + recorder.recording.checkpoints.capacity() * size_of::<Checkpoint>();
        assert_eq!(
            recorder.heap_capacity_bytes(),
            storage_capacity + snapshot_capacity + payload_capacity
        );
    }
}
