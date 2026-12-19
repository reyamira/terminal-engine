//! Opt-in, append-only native recording. Recovery trusts native snapshot bytes.
//! Output and initial snapshots can contain secrets even without input consent.
mod file;
mod reader;
#[cfg(test)]
mod tests;
mod writer;

use super::{Checkpoint, RecordedEvent, Recording, Size};
use crate::stream::InputOrigin;
pub use file::JournalFileWriter;
use serde::{Deserialize, Serialize};
use std::{io, time::Duration};
pub use writer::{JournalHandle, JournalWriter};

const MAGIC: &[u8; 8] = b"TEJNL001";

/// File-worker synchronization policy. Startup, explicit flush, and stop always
/// synchronize accepted frames, regardless of this policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JournalDurability {
    /// Synchronize each frame before the worker writes the next frame.
    #[default]
    EveryFrame,
    /// Synchronize a bounded group of frames already available to the worker.
    /// The worker never waits to fill a group and uses no timer.
    GroupCommit {
        max_frames: usize,
        /// Maximum group bytes. A larger individual frame gets its own group.
        max_bytes: usize,
    },
    /// Write frames immediately, but synchronize only at flush, stop, or drop.
    /// A crash can lose every frame after the last successful explicit barrier.
    OnFlush,
}

/// Separate consent for client input and automatic/host terminal replies.
#[derive(Clone, Copy, Debug)]
pub struct JournalOptions {
    pub record_input: bool,
    pub record_replies: bool,
    /// Maximum encoded frame size, including the initial native snapshot.
    pub max_frame_bytes: usize,
    /// File-worker synchronization policy. Generic writers still flush each frame.
    pub durability: JournalDurability,
    /// Durable files only: queued bytes plus the worker's current write/sync group.
    /// Capture stops with a sticky WouldBlock error instead of blocking the owner.
    pub max_pending_bytes: usize,
    /// Durable files only: maximum queued frames, excluding the worker's active frame.
    pub max_pending_frames: usize,
}
impl Default for JournalOptions {
    fn default() -> Self {
        Self {
            record_input: false,
            record_replies: false,
            max_frame_bytes: 64 * 1024 * 1024,
            max_pending_bytes: 64 * 1024 * 1024 + 4,
            max_pending_frames: 128,
            durability: JournalDurability::EveryFrame,
        }
    }
}

/// Hard bounds apply before allocating a frame or decoding its JSON.
#[derive(Clone, Copy, Debug)]
pub struct JournalReadLimits {
    pub max_frame_bytes: usize,
    pub max_total_bytes: u64,
    pub max_frames: usize,
}
impl Default for JournalReadLimits {
    fn default() -> Self {
        Self {
            max_frame_bytes: 64 * 1024 * 1024,
            max_total_bytes: 256 * 1024 * 1024,
            max_frames: 1_000_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryStatus {
    Complete,
    /// EOF between complete frames, without an explicit stop.
    Open,
    /// A final length or payload was incomplete. Complete frames remain usable.
    IncompleteTail,
}

/// Metadata never enters the replay terminal or its transport.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalSideEvent {
    pub at: Duration,
    /// Native event boundary associated with this metadata.
    pub event_index: usize,
    pub kind: JournalSideEventKind,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum JournalSideEventKind {
    InputOrigin {
        origin: InputOrigin,
    },
    Reply {
        bytes: Vec<u8>,
    },
    /// Serialized MouseInput, including cell fractions and modifiers.
    Pointer {
        data: serde_json::Value,
    },
    Drained,
}

/// A replayable prefix plus origin-separated metadata and recovery boundaries.
#[derive(Debug)]
pub struct JournalRecovery {
    pub recording: Recording,
    pub side_events: Vec<JournalSideEvent>,
    pub status: RecoveryStatus,
    /// Offset immediately after the last complete frame. No file is modified.
    pub valid_bytes: u64,
}
impl JournalRecovery {
    /// Decode only trusted native recordings. Bounds do not sandbox native snapshots.
    /// Malformed complete frames fail. An unfinished image output is discarded with its suffix.
    /// Versions 1 and 2 have no checksum. Valid-JSON byte changes can remain undetected.
    /// Save the recovered recording with `Recording::to_json` to migrate its frames.
    pub fn read(reader: impl io::Read, limits: JournalReadLimits) -> crate::Result<Self> {
        reader::recover(reader, limits)
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    size: Size,
    initial_viewport_row: Option<usize>,
    checkpoint: Checkpoint,
}
#[derive(Serialize)]
struct HeaderRef<'a> {
    version: u32,
    size: Size,
    initial_viewport_row: Option<usize>,
    checkpoint: &'a Checkpoint,
}
#[derive(Serialize, Deserialize)]
struct Entry<T> {
    at: Duration,
    event: T,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum OwnedEvent {
    Output {
        bytes: Vec<u8>,
        #[serde(default)]
        images_pending: bool,
    },
    Images {
        images: Vec<crate::ImageTransfer>,
    },
    Input {
        origin: InputOrigin,
        bytes: Vec<u8>,
    },
    Reply {
        bytes: Vec<u8>,
    },
    Pointer {
        data: serde_json::Value,
    },
    Resize {
        size: Size,
    },
    Exited {
        code: i32,
    },
    Marker {
        label: String,
    },
    Drained,
    Stopped,
}
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BorrowedEvent<'a> {
    Output {
        bytes: &'a [u8],
        images_pending: bool,
    },
    Images {
        images: &'a [crate::ImageTransfer],
    },
    Input {
        origin: InputOrigin,
        bytes: &'a [u8],
    },
    Reply {
        bytes: &'a [u8],
    },
    Pointer {
        data: &'a serde_json::Value,
    },
    Resize {
        size: Size,
    },
    Exited {
        code: i32,
    },
    Marker {
        label: &'a str,
    },
    Drained,
    Stopped,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn started() -> RecordedEvent {
    RecordedEvent {
        at: Duration::ZERO,
        kind: super::Event::Started,
    }
}
