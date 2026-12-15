use super::{Checkpoint, Event, Options, RecordedEvent, Recording, Size};
use crate::{PtySize, Result};
use std::time::{Duration, Instant};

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
        continuation: Option<crate::CheckpointContinuation>,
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
                version: 2,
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
                    continuation,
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
            if let Some(continuation) = &checkpoint.continuation {
                bytes = bytes.saturating_add(continuation.heap_capacity_bytes());
            }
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
    pub fn checkpoint(&mut self, snapshot: Vec<u8>, continuation: crate::CheckpointContinuation) {
        self.recording.checkpoints.push(Checkpoint {
            at: self.recording.duration(),
            event_index: self.recording.events.len(),
            snapshot,
            continuation: Some(continuation),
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
mod memory_tests {
    use super::{Checkpoint, Event, Options, RecordedEvent, SessionRecorder};
    use crate::PtySize;
    use std::mem::size_of;

    #[test]
    fn retained_capacity_includes_spare_payload_and_checkpoint_storage() {
        let mut snapshot = Vec::with_capacity(512);
        let snapshot_capacity = snapshot.capacity();
        snapshot.push(1);
        let mut recorder = SessionRecorder::new(
            snapshot,
            None,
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
