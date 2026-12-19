use super::{Disclosure, Limits};
use crate::{
    CheckpointContinuation, Result, Session, SessionOptions,
    recording::{Event, RecordedEvent, RetentionLimit, Size},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Opaque native data. Import stores these bytes without interpreting them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeState {
    pub snapshot: Vec<u8>,
    pub continuation: Option<CheckpointContinuation>,
}

/// Visible initial state plus exact output bytes and dimension changes.
/// Unlike asciicast, arbitrary non-UTF-8 output survives this representation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Recording {
    pub initial_size: Size,
    pub initial_ansi: String,
    pub events: Vec<RecordedEvent>,
    pub native_initial: Option<NativeState>,
    pub retention_stop: Option<RetentionLimit>,
}

/// A restored, process-free terminal. Input events remain inert metadata.
pub struct Replay {
    pub session: Session,
    pub position: Duration,
    pub exit_code: Option<i32>,
}

impl Recording {
    pub(super) fn capture(
        source: &crate::recording::Recording,
        disclosure: Disclosure,
        limits: Limits,
    ) -> Result<Self> {
        super::data::validate_size(source.initial_size(), limits)?;
        if source.events().len() > limits.max_events || source.duration() > limits.max_duration {
            return Err(crate::Error::invalid("exchange recording limit exceeded"));
        }
        let payload_bytes = source
            .events()
            .iter()
            .filter(|event| disclosure.input || !matches!(event.kind, Event::Input { .. }))
            .fold(0usize, |total, event| {
                total.saturating_add(event_payload_bytes(&event.kind, disclosure.images))
            });
        if payload_bytes > limits.max_bytes {
            return Err(crate::Error::invalid(
                "exchange recording byte limit exceeded",
            ));
        }
        let initial_ansi = source.initial_ansi()?;
        let native_bytes = if disclosure.native_snapshots {
            let checkpoint = &source.checkpoints()[0];
            checkpoint.snapshot().len().saturating_add(
                checkpoint
                    .continuation()
                    .map_or(0, CheckpointContinuation::heap_capacity_bytes),
            )
        } else {
            0
        };
        if payload_bytes
            .saturating_add(initial_ansi.len())
            .saturating_add(native_bytes)
            > limits.max_bytes
        {
            return Err(crate::Error::invalid(
                "exchange recording byte limit exceeded",
            ));
        }
        let native_initial = if disclosure.native_snapshots {
            let checkpoint = &source.checkpoints()[0];
            Some(NativeState {
                snapshot: checkpoint.snapshot().to_vec(),
                continuation: checkpoint.continuation().cloned(),
            })
        } else {
            None
        };
        Ok(Self {
            initial_size: source.initial_size(),
            initial_ansi,
            events: source
                .events()
                .iter()
                .filter(|event| disclosure.input || !matches!(event.kind, Event::Input { .. }))
                .map(|event| match &event.kind {
                    Event::OutputWithImages { bytes, .. } if !disclosure.images => RecordedEvent {
                        at: event.at,
                        kind: Event::Output {
                            bytes: bytes.clone(),
                        },
                    },
                    _ => event.clone(),
                })
                .collect(),
            native_initial,
            retention_stop: source.retention_stop_reason(),
        })
    }

    pub(super) fn has_images(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event.kind, Event::OutputWithImages { .. }))
    }

    pub(super) fn strip_images(&mut self) -> bool {
        let mut stripped = false;
        for event in &mut self.events {
            if let Event::OutputWithImages { bytes, .. } = &mut event.kind {
                event.kind = Event::Output {
                    bytes: std::mem::take(bytes),
                };
                stripped = true;
            }
        }
        stripped
    }

    pub fn duration(&self) -> Duration {
        self.events.last().map_or(Duration::ZERO, |event| event.at)
    }

    /// Replay portable content without a transport or host image-resource access.
    /// Imported metadata and semantic entries are never applied as host actions.
    pub fn replay(
        &self,
        position: Duration,
        options: SessionOptions,
        limits: Limits,
    ) -> Result<Replay> {
        self.replay_with_native_trust(position, options, false, limits)
    }

    /// `trust_native_snapshot` must come from the host, not archive metadata.
    /// Native decoding is unsuitable for files from an untrusted source.
    /// This trusts only native decoding. File, temporary-file and shared-memory
    /// image access stay disabled, even when enabled in `options`.
    pub fn replay_with_native_trust(
        &self,
        position: Duration,
        mut options: SessionOptions,
        trust_native_snapshot: bool,
        limits: Limits,
    ) -> Result<Replay> {
        self.validate(limits)?;
        // A live session's resource grants must not follow its options into
        // imported output. Temporary image transfers can also delete host files.
        options.restrict_replay_host_resources();
        let size = self.initial_size;
        options.columns = size.columns;
        options.rows = size.rows;
        options.cell_width = size.cell_width;
        options.cell_height = size.cell_height;
        options.image_storage_limit = options
            .image_storage_limit
            .min(u64::try_from(limits.max_image_bytes).unwrap_or(u64::MAX));
        options.scrollback_max_bytes = Some(
            options
                .scrollback_max_bytes
                .unwrap_or(limits.max_bytes)
                .min(limits.max_bytes),
        );
        let mut session = if let Some(native) = self
            .native_initial
            .as_ref()
            .filter(|_| trust_native_snapshot)
        {
            match &native.continuation {
                Some(continuation) => {
                    Session::restore_with_continuation(&native.snapshot, continuation, options)?
                }
                None => Session::restore(&native.snapshot, options)?,
            }
        } else {
            let mut session = Session::replay(options)?;
            session.feed(self.initial_ansi.as_bytes())?;
            session
        };
        let position = position.min(self.duration());
        let mut exit_code = None;
        for event in self.events.iter().take_while(|event| event.at <= position) {
            crate::recording::apply_event(&mut session, &event.kind, &mut exit_code)?;
        }
        Ok(Replay {
            session,
            position,
            exit_code,
        })
    }

    pub(super) fn validate(&self, limits: Limits) -> Result<(usize, usize)> {
        super::data::validate_size(self.initial_size, limits)?;
        if self.events.len() > limits.max_events || self.duration() > limits.max_duration {
            return Err(crate::Error::data("exchange recording limit exceeded"));
        }
        let native_bytes = self.native_initial.as_ref().map_or(0, |native| {
            native.snapshot.len().saturating_add(
                native
                    .continuation
                    .as_ref()
                    .map_or(0, CheckpointContinuation::heap_capacity_bytes),
            )
        });
        let payload_bytes = self.events.iter().fold(
            self.initial_ansi.len().saturating_add(native_bytes),
            |total, event| total.saturating_add(event_payload_bytes(&event.kind, true)),
        );
        if payload_bytes > limits.max_bytes {
            return Err(crate::Error::data("exchange recording byte limit exceeded"));
        }
        if !matches!(
            self.events.first(),
            Some(RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Started
            })
        ) {
            return Err(crate::Error::data(
                "exchange recording must start at time zero",
            ));
        }
        if !matches!(
            self.events.last().map(|event| &event.kind),
            Some(Event::Stopped)
        ) {
            return Err(crate::Error::data("exchange recording must end with stop"));
        }
        let mut previous = Duration::ZERO;
        let (mut count, mut pixels) = (0usize, 0usize);
        for (index, event) in self.events.iter().enumerate() {
            if event.at < previous {
                return Err(crate::Error::data("exchange event times must be monotonic"));
            }
            match event.kind {
                Event::OutputWithImages {
                    ref bytes,
                    ref images,
                } => {
                    count = count.saturating_add(images.len());
                    if images.is_empty() || count > limits.max_images {
                        return Err(crate::Error::data("invalid recording image count"));
                    }
                    crate::ImageTransfer::validate_all(bytes, images)?;
                    for transfer in images {
                        pixels = pixels.saturating_add(transfer.image.pixels.len());
                    }
                    if pixels > limits.max_image_bytes {
                        return Err(crate::Error::data("recording image byte limit exceeded"));
                    }
                }
                Event::Resize { size } => super::data::validate_size(size, limits)?,
                Event::Started if index != 0 => {
                    return Err(crate::Error::data("duplicate exchange recording start"));
                }
                Event::Stopped if index + 1 != self.events.len() => {
                    return Err(crate::Error::data("events follow exchange recording stop"));
                }
                _ => {}
            }
            previous = event.at;
        }
        Ok((count, pixels))
    }
}

fn event_payload_bytes(event: &Event, include_images: bool) -> usize {
    match event {
        Event::Output { bytes } | Event::Input { bytes } => bytes.len(),
        Event::OutputWithImages { bytes, images } if include_images => images.iter().fold(
            bytes
                .len()
                .saturating_add(std::mem::size_of_val(images.as_slice())),
            |size, transfer| size.saturating_add(transfer.image.pixels.len()),
        ),
        Event::OutputWithImages { bytes, .. } => bytes.len(),
        Event::Marker { label } => label.len(),
        _ => 0,
    }
}
