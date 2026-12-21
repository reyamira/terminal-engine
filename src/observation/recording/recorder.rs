use super::retention::reserve_bounded;
use super::{
    Checkpoint, Event, Options, RecordedEvent, Recording, RetentionLimit, RetentionLimits,
    RetentionStatus, Size,
};
use crate::{PtySize, Result};
use std::time::Duration;
use web_time::Instant;

/// Session hooks call this only after the corresponding operation succeeds.
/// Terminal replies must never pass through `input`.
pub(crate) struct SessionRecorder {
    started: Instant,
    options: Options,
    recording: Recording,
    exit_code: Option<i32>,
    limits: Option<RetentionLimits>,
    payload_heap_bytes: usize,
}

impl SessionRecorder {
    pub fn new(
        initial_snapshot: Vec<u8>,
        continuation: Option<crate::CheckpointContinuation>,
        size: PtySize,
        options: Options,
        initial_viewport_row: Option<usize>,
    ) -> Result<Self> {
        Self::new_with_limits(
            initial_snapshot,
            continuation,
            size,
            options,
            initial_viewport_row,
            None,
        )
    }

    pub fn new_with_limits(
        initial_snapshot: Vec<u8>,
        continuation: Option<crate::CheckpointContinuation>,
        size: PtySize,
        options: Options,
        initial_viewport_row: Option<usize>,
        limits: Option<RetentionLimits>,
    ) -> Result<Self> {
        if initial_snapshot.is_empty() {
            return Err(crate::Error::data(
                "recording requires a nonempty native snapshot",
            ));
        }
        let size = Size::from_pty(size)?;
        let payload_heap_bytes = initial_snapshot.capacity().saturating_add(
            continuation
                .as_ref()
                .map_or(0, |state| state.heap_capacity_bytes()),
        );
        let mut recorder = Self {
            started: Instant::now(),
            options,
            exit_code: None,
            limits,
            payload_heap_bytes,
            recording: Recording {
                version: 2,
                size,
                initial_viewport_row,
                retention_stop: None,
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
        };
        if let Some(limits) = limits {
            if limits.max_events < 2 {
                return Err(crate::Error::data(
                    "recording retention requires two lifecycle events",
                ));
            }
            // Reserve the final stop event before accepting any captured data.
            recorder.recording.events.reserve_exact(1);
            if recorder.heap_capacity_bytes() > limits.max_heap_bytes {
                return Err(crate::Error::data(
                    "initial checkpoint exceeds recording retention limit",
                ));
            }
        }
        Ok(recorder)
    }

    pub fn records_input(&self) -> bool {
        self.options.record_input && self.is_active()
    }

    pub fn is_active(&self) -> bool {
        self.recording.retention_stop.is_none()
    }

    pub fn status(&self) -> RetentionStatus {
        RetentionStatus {
            limits: self.limits,
            stopped: self.recording.retention_stop,
            retained_events: self.recording.events.len(),
            retained_heap_bytes: self.heap_capacity_bytes(),
        }
    }

    /// Retained buffers, excluding the recorder's own allocation.
    pub(crate) fn heap_capacity_bytes(&self) -> usize {
        self.payload_heap_bytes
            .saturating_add(
                self.recording
                    .events
                    .capacity()
                    .saturating_mul(std::mem::size_of::<RecordedEvent>()),
            )
            .saturating_add(
                self.recording
                    .checkpoints
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Checkpoint>()),
            )
    }

    pub fn output(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() && self.prepare_event(bytes.len()) {
            self.push_unchecked(
                Event::Output {
                    bytes: bytes.to_vec(),
                },
                self.started.elapsed(),
            );
        }
    }

    pub fn output_with_images(&mut self, bytes: &[u8], images: Vec<crate::ImageTransfer>) {
        if images.is_empty() {
            self.output(bytes);
            return;
        }
        let payload = bytes
            .len()
            .saturating_add(crate::ImageTransfer::heap_capacity_bytes(&images));
        if !bytes.is_empty() && self.prepare_event(payload) {
            self.recording.version = 3;
            self.push_unchecked(
                Event::OutputWithImages {
                    bytes: bytes.to_vec(),
                    images,
                },
                self.started.elapsed(),
            );
        }
    }

    pub fn input(&mut self, bytes: &[u8]) {
        if self.records_input() && !bytes.is_empty() && self.prepare_event(bytes.len()) {
            self.push_unchecked(
                Event::Input {
                    bytes: bytes.to_vec(),
                },
                self.started.elapsed(),
            );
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
        if self.is_active() && self.exit_code.is_none() {
            self.push(Event::Exited { code });
            if self.is_active() {
                self.exit_code = Some(code);
            }
        }
    }

    pub fn checkpoint_due(&self) -> bool {
        let previous = self.recording.checkpoints.last().unwrap();
        self.is_active()
            && self.recording.events.len() > previous.event_index
            && self.recording.duration().saturating_sub(previous.at)
                >= self.options.checkpoint_interval
    }

    /// The snapshot must reflect all events submitted so far, on the session thread.
    pub fn checkpoint(&mut self, snapshot: Vec<u8>, continuation: crate::CheckpointContinuation) {
        if !self.is_active() {
            return;
        }
        let checkpoint = Checkpoint {
            at: self.recording.duration(),
            event_index: self.recording.events.len(),
            snapshot,
            continuation: Some(continuation),
            exit_code: self.exit_code,
        };
        let payload = checkpoint.heap_capacity_bytes();
        if let Some(limits) = self.limits {
            let bytes = self.heap_capacity_bytes().saturating_add(payload);
            let needed = self.recording.checkpoints.len() + 1;
            let growth = needed
                .saturating_sub(self.recording.checkpoints.capacity())
                .saturating_mul(std::mem::size_of::<Checkpoint>());
            if bytes.saturating_add(growth) > limits.max_heap_bytes {
                self.stop_at_limit(RetentionLimit::HeapBytes);
                return;
            }
            let max_capacity = self.recording.checkpoints.capacity()
                + (limits.max_heap_bytes - bytes) / std::mem::size_of::<Checkpoint>();
            reserve_bounded(&mut self.recording.checkpoints, needed, max_capacity);
        }
        self.payload_heap_bytes = self.payload_heap_bytes.saturating_add(payload);
        self.recording.checkpoints.push(checkpoint);
    }

    pub fn finish(mut self) -> Recording {
        if self.is_active() {
            self.push_unchecked(Event::Stopped, self.started.elapsed());
        }
        self.recording
    }

    fn push(&mut self, kind: Event) {
        if self.prepare_event(kind.heap_capacity_bytes()) {
            self.push_unchecked(kind, self.started.elapsed());
        }
    }

    fn push_unchecked(&mut self, kind: Event, at: Duration) {
        self.payload_heap_bytes = self
            .payload_heap_bytes
            .saturating_add(kind.heap_capacity_bytes());
        self.recording.events.push(RecordedEvent { at, kind });
    }

    fn stop_at_limit(&mut self, reason: RetentionLimit) {
        self.recording.retention_stop = Some(reason);
        // Stop exactly at the last retained boundary, not at an uncaptured mutation.
        self.push_unchecked(Event::Stopped, self.recording.duration());
    }

    fn prepare_event(&mut self, payload: usize) -> bool {
        if !self.is_active() {
            return false;
        }
        if let Some(limits) = self.limits {
            let needed = self.recording.events.len().saturating_add(2);
            if needed > limits.max_events {
                self.stop_at_limit(RetentionLimit::Events);
                return false;
            }
            let bytes = self.heap_capacity_bytes().saturating_add(payload);
            let growth = needed
                .saturating_sub(self.recording.events.capacity())
                .saturating_mul(std::mem::size_of::<RecordedEvent>());
            if bytes.saturating_add(growth) > limits.max_heap_bytes {
                self.stop_at_limit(RetentionLimit::HeapBytes);
                return false;
            }
            let max_capacity = self.recording.events.capacity()
                + (limits.max_heap_bytes - bytes) / std::mem::size_of::<RecordedEvent>();
            reserve_bounded(
                &mut self.recording.events,
                needed,
                max_capacity.min(limits.max_events),
            );
        }
        true
    }
}

#[cfg(test)]
mod memory_tests {
    use super::{
        Checkpoint, Event, Options, RecordedEvent, RetentionLimit, RetentionLimits, SessionRecorder,
    };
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

    fn bounded(limits: RetentionLimits) -> crate::Result<SessionRecorder> {
        SessionRecorder::new_with_limits(
            vec![1; 128],
            None,
            PtySize {
                columns: 8,
                rows: 2,
                width: 64,
                height: 32,
            },
            Options::default(),
            None,
            Some(limits),
        )
    }

    #[test]
    fn retention_reserves_stop_and_rejects_an_initial_checkpoint_that_cannot_fit() {
        let minimum = 128 + 2 * size_of::<RecordedEvent>() + size_of::<Checkpoint>();
        assert!(
            bounded(RetentionLimits {
                max_events: 1,
                max_heap_bytes: minimum
            })
            .is_err()
        );
        assert!(
            bounded(RetentionLimits {
                max_events: 2,
                max_heap_bytes: minimum - 1
            })
            .is_err()
        );
        let recorder = bounded(RetentionLimits {
            max_events: 2,
            max_heap_bytes: minimum,
        })
        .unwrap();
        assert_eq!(recorder.finish().retained_heap_bytes(), minimum);
        let mut recorder = bounded(RetentionLimits {
            max_events: 2,
            max_heap_bytes: minimum,
        })
        .unwrap();
        recorder.exited(42);
        recorder.exited(43);
        assert_eq!(recorder.status().stopped, Some(RetentionLimit::Events));
        let recording = recorder.finish();
        assert_eq!(recording.events().len(), 2);
        assert!(matches!(recording.events()[1].kind, Event::Stopped));
        assert_eq!(recording.retained_heap_bytes(), minimum);
    }

    #[test]
    fn checkpoint_limit_includes_spare_snapshot_and_continuation_buffers() {
        for large_snapshot in [true, false] {
            let limits = RetentionLimits {
                max_events: 100,
                max_heap_bytes: 4096,
            };
            let mut recorder = bounded(limits).unwrap();
            recorder.output(b"A");
            let before = recorder.heap_capacity_bytes();
            let mut snapshot = Vec::with_capacity(if large_snapshot { 8192 } else { 1 });
            snapshot.push(1);
            let continuation: crate::CheckpointContinuation =
                serde_json::from_str(r#"{"version":1,"applied_bytes":1,"pending_extension":[]}"#)
                    .unwrap();
            let continuation = continuation
                .with_replay_state(Vec::with_capacity(if large_snapshot { 0 } else { 8192 }))
                .unwrap();
            recorder.checkpoint(snapshot, continuation);
            assert_eq!(recorder.status().stopped, Some(RetentionLimit::HeapBytes));
            assert_eq!(recorder.heap_capacity_bytes(), before);
            assert!(!recorder.checkpoint_due());
            let recording = recorder.finish();
            assert_eq!(recording.checkpoints().len(), 1);
            assert_eq!(recording.retained_heap_bytes(), before);
            assert!(recording.retained_heap_bytes() <= limits.max_heap_bytes);
        }
    }

    #[test]
    fn retention_bounds_hold_across_event_and_checkpoint_capacity_growth() {
        let minimum = 128 + 2 * size_of::<RecordedEvent>() + size_of::<Checkpoint>();
        for max_events in [2, 3, 4, 5, 16, 17, 65] {
            for extra in [0, 1, 63, 128, 255, 1024, 4096, 16384] {
                let limits = RetentionLimits {
                    max_events,
                    max_heap_bytes: minimum + extra,
                };
                let mut recorder = bounded(limits).unwrap();
                for index in 0..80 {
                    recorder.output(&[b'x'; 31]);
                    if index % 4 == 3 && recorder.is_active() {
                        let continuation = serde_json::from_str(
                            r#"{"version":1,"applied_bytes":0,"pending_extension":[]}"#,
                        )
                        .unwrap();
                        recorder.checkpoint(vec![1; 129], continuation);
                    }
                    assert!(recorder.heap_capacity_bytes() <= limits.max_heap_bytes);
                    assert!(recorder.status().retained_events <= limits.max_events);
                }
                let recording = recorder.finish();
                assert!(recording.retained_heap_bytes() <= limits.max_heap_bytes);
                assert!(recording.events().len() <= limits.max_events);
            }
        }
    }
}
