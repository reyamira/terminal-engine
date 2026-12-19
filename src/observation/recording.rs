//! Session event capture and process-free playback.
//!
//! Input capture is disabled unless the caller explicitly enables it.

mod asciicast;
mod journal;
mod playback;
mod recorder;
mod retention;
mod validation;

pub use asciicast::{AsciicastExportOptions, AsciicastImportOptions, AsciicastVersion};
pub use journal::{
    JournalDurability, JournalFileWriter, JournalHandle, JournalOptions, JournalReadLimits,
    JournalRecovery, JournalSideEvent, JournalSideEventKind, JournalWriter, RecoveryStatus,
};
pub use playback::Playback;
pub(crate) use recorder::SessionRecorder;
pub use retention::{RetentionLimit, RetentionLimits, RetentionStatus};

#[cfg(test)]
use crate::PtySize;
use crate::Result;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Controls data capture. Checkpoints contain complete native VT state.
#[derive(Clone, Debug)]
#[non_exhaustive]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Event {
    Started,
    Output {
        bytes: Vec<u8>,
    },
    /// Original output with owned decoded external image acquisitions.
    OutputWithImages {
        bytes: Vec<u8>,
        images: Vec<crate::ImageTransfer>,
    },
    Input {
        bytes: Vec<u8>,
    },
    Resize {
        size: Size,
    },
    Exited {
        code: i32,
    },
    Stopped,
    Marker {
        label: String,
    },
}

impl Event {
    pub fn output_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Output { bytes } | Self::OutputWithImages { bytes, .. } => Some(bytes),
            _ => None,
        }
    }

    fn heap_capacity_bytes(&self) -> usize {
        match self {
            Self::Output { bytes } | Self::Input { bytes } => bytes.capacity(),
            Self::OutputWithImages { bytes, images } => bytes
                .capacity()
                .saturating_add(crate::ImageTransfer::heap_capacity_bytes(images)),
            Self::Marker { label } => label.capacity(),
            _ => 0,
        }
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation: Option<crate::CheckpointContinuation>,
    exit_code: Option<i32>,
}

impl Checkpoint {
    fn heap_capacity_bytes(&self) -> usize {
        self.snapshot.capacity().saturating_add(
            self.continuation
                .as_ref()
                .map_or(0, |state| state.heap_capacity_bytes()),
        )
    }

    pub fn position(&self) -> Duration {
        self.at
    }
    pub fn event_index(&self) -> usize {
        self.event_index
    }
    pub fn snapshot(&self) -> &[u8] {
        &self.snapshot
    }
    pub fn continuation(&self) -> Option<&crate::CheckpointContinuation> {
        self.continuation.as_ref()
    }

    fn restore(&self, options: crate::SessionOptions) -> Result<crate::Session> {
        let session = match &self.continuation {
            Some(continuation) => {
                crate::Session::restore_with_continuation(&self.snapshot, continuation, options)?
            }
            None => crate::Session::restore(&self.snapshot, options)?,
        };
        if let Some(code) = self.exit_code {
            session.observe_recorded_exit(code);
        }
        Ok(session)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retention_stop: Option<RetentionLimit>,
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

    /// Present when capture stopped at a limit. Later events were not captured.
    /// The retained recording remains a replayable prefix.
    pub fn retention_stop_reason(&self) -> Option<RetentionLimit> {
        self.retention_stop
    }

    /// Retained buffers, excluding this value and allocator overhead.
    pub fn retained_heap_bytes(&self) -> usize {
        let payload_bytes = self.events.iter().fold(0usize, |total, event| {
            total.saturating_add(event.kind.heap_capacity_bytes())
        });
        let payload_bytes = self
            .checkpoints
            .iter()
            .fold(payload_bytes, |total, checkpoint| {
                total.saturating_add(checkpoint.heap_capacity_bytes())
            });
        payload_bytes
            .saturating_add(
                self.events
                    .capacity()
                    .saturating_mul(std::mem::size_of::<RecordedEvent>()),
            )
            .saturating_add(
                self.checkpoints
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Checkpoint>()),
            )
    }

    pub fn to_json(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(crate::Error::from)
    }

    /// Read a native recording from a trusted source. Playback decodes native snapshots.
    /// Use standard asciicast import for untrusted interchange files.
    /// Existing recordings retain their source version when saved again.
    /// JSON has no checksum; validation cannot detect every valid-JSON byte change.
    /// This does not convert snapshots between incompatible native builds.
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        let recording: Self = serde_json::from_slice(bytes)?;
        recording.validate()?;
        Ok(recording)
    }
}

pub(crate) fn apply_event(
    session: &mut crate::Session,
    event: &Event,
    exit_code: &mut Option<i32>,
) -> Result<()> {
    match event {
        Event::Output { bytes } => session.feed_with_images(bytes, &[])?,
        Event::OutputWithImages { bytes, images } => session.feed_with_images(bytes, images)?,
        Event::Resize { size } => {
            session.resize(size.columns, size.rows, size.cell_width, size.cell_height)?
        }
        Event::Exited { code } => *exit_code = Some(*code),
        Event::Started | Event::Stopped | Event::Input { .. } | Event::Marker { .. } => {
            return Ok(());
        }
    }
    // Output can follow exit, as with a live process's final drain. Late shell
    // reports must not leave an active command after the recorded process ended.
    if let Some(code) = *exit_code {
        session.observe_recorded_exit(code);
    }
    Ok(())
}

// File contents must reach storage before their directory entry is synchronized.
// A bare filename belongs to the current directory, not an empty path.
pub(crate) fn sync_parent_directory(path: &std::path::Path) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    std::fs::File::open(parent)?.sync_all()
}

#[cfg(test)]
mod compatibility;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod image_tests;
