use super::{
    Entry, Header, JournalReadLimits, JournalRecovery, JournalSideEvent, JournalSideEventKind,
    MAGIC, OwnedEvent, RecoveryStatus, invalid, started,
};
use crate::{
    Result,
    recording::{Event, RecordedEvent, Recording},
};
use std::{
    io::{self, Read},
    time::Duration,
};

pub(super) fn recover(reader: impl Read, limits: JournalReadLimits) -> Result<JournalRecovery> {
    let mut reader = Frames {
        reader,
        limits,
        consumed: 0,
        valid: 0,
        count: 0,
        scratch: Vec::new(),
    };
    let mut magic = [0; 8];
    if reader.read_part(&mut magic)? != magic.len() || &magic != MAGIC {
        return Err(invalid("missing journal header").into());
    }
    let header: Header = match reader.next()? {
        Frame::Complete(bytes) => serde_json::from_slice(bytes)?,
        _ => return Err(invalid("incomplete journal header").into()),
    };
    if !matches!(header.version, 1 | 2) {
        return Err(invalid("unsupported journal version").into());
    }
    let mut recording = Recording {
        version: 2,
        size: header.size,
        initial_viewport_row: header.initial_viewport_row,
        events: vec![
            started(),
            RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Stopped,
            },
        ],
        checkpoints: vec![header.checkpoint],
        retention_stop: None,
    };
    // Validate the initial continuation before accepting any suffix.
    recording.validate()?;
    recording.events.pop();
    let mut side_events = Vec::new();
    let mut previous = Duration::ZERO;
    let mut stopped = false;
    let mut pending_output = None;
    let status = loop {
        let entry: Entry<OwnedEvent> = match reader.next()? {
            Frame::Complete(bytes) if !stopped => serde_json::from_slice(bytes)?,
            Frame::Complete(_) => return Err(invalid("data follows journal stop").into()),
            Frame::End => {
                break if stopped {
                    RecoveryStatus::Complete
                } else {
                    RecoveryStatus::Open
                };
            }
            Frame::Tail if !stopped => break RecoveryStatus::IncompleteTail,
            Frame::Tail => return Err(invalid("data follows journal stop").into()),
        };
        if entry.at < previous {
            return Err(invalid("journal time moved backwards").into());
        }
        previous = entry.at;
        let mut metadata = None;
        let event = match entry.event {
            OwnedEvent::Output {
                bytes,
                images_pending,
            } => {
                if pending_output.is_some() {
                    return Err(invalid("output follows unfinished image acquisition").into());
                }
                if images_pending {
                    pending_output = Some((recording.events.len(), side_events.len()));
                }
                Some(Event::Output { bytes })
            }
            OwnedEvent::Images { images } => {
                let index = pending_output
                    .take()
                    .map(|(index, _)| index)
                    .or_else(|| {
                        recording
                            .events
                            .iter()
                            .rposition(|event| event.kind.output_bytes().is_some())
                    })
                    .ok_or_else(|| invalid("image acquisition has no output"))?;
                let event = &mut recording.events[index];
                let Event::Output { bytes } = &mut event.kind else {
                    return Err(invalid("duplicate image acquisition for output").into());
                };
                crate::ImageTransfer::validate_all(bytes, &images)?;
                if !images.is_empty() {
                    let bytes = std::mem::take(bytes);
                    event.kind = Event::OutputWithImages { bytes, images };
                    recording.version = 3;
                }
                None
            }
            OwnedEvent::Input { origin, bytes } => {
                metadata = Some(JournalSideEventKind::InputOrigin { origin });
                Some(Event::Input { bytes })
            }
            OwnedEvent::Resize { size } => {
                size.validate()?;
                Some(Event::Resize { size })
            }
            OwnedEvent::Exited { code } => Some(Event::Exited { code }),
            OwnedEvent::Marker { label } => Some(Event::Marker { label }),
            OwnedEvent::Stopped => {
                if pending_output.is_some() {
                    return Err(invalid("stop follows unfinished image acquisition").into());
                }
                stopped = true;
                Some(Event::Stopped)
            }
            OwnedEvent::Reply { bytes } => {
                metadata = Some(JournalSideEventKind::Reply { bytes });
                None
            }
            OwnedEvent::Pointer { data } => {
                // Enforce the engine's structured pointer schema, not arbitrary JSON.
                let pointer: crate::MouseInput = serde::Deserialize::deserialize(&data)?;
                if !pointer.column_fraction.is_finite()
                    || !(0.0..1.0).contains(&pointer.column_fraction)
                    || !pointer.row_fraction.is_finite()
                    || !(0.0..1.0).contains(&pointer.row_fraction)
                {
                    return Err(invalid("invalid journal pointer fractions").into());
                }
                metadata = Some(JournalSideEventKind::Pointer { data });
                None
            }
            OwnedEvent::Drained => {
                metadata = Some(JournalSideEventKind::Drained);
                None
            }
        };
        if let Some(kind) = metadata {
            side_events.push(JournalSideEvent {
                at: entry.at,
                event_index: recording.events.len(),
                kind,
            });
        }
        if let Some(kind) = event {
            recording.events.push(RecordedEvent { at: entry.at, kind });
        }
    };
    if let Some((events, metadata)) = pending_output {
        recording.events.truncate(events);
        side_events.truncate(metadata);
        previous = recording.duration();
    }
    if !stopped {
        recording.events.push(RecordedEvent {
            at: previous,
            kind: Event::Stopped,
        });
    }
    recording.validate()?;
    Ok(JournalRecovery {
        recording,
        side_events,
        status,
        valid_bytes: reader.valid,
    })
}

struct Frames<R> {
    reader: R,
    limits: JournalReadLimits,
    consumed: u64,
    valid: u64,
    count: usize,
    scratch: Vec<u8>,
}
enum Frame<'a> {
    Complete(&'a [u8]),
    End,
    Tail,
}
impl<R: Read> Frames<R> {
    fn read_part(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let mut read = 0;
        while read < bytes.len() {
            // Read one byte at the limit to distinguish exact EOF from excess data.
            let remaining = self.limits.max_total_bytes.saturating_sub(self.consumed);
            let capacity = bytes.len() - read;
            let take = capacity.min(usize::try_from(remaining).unwrap_or(usize::MAX).max(1));
            let count = match self.reader.read(&mut bytes[read..read + take]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            self.consumed = self
                .consumed
                .checked_add(count as u64)
                .ok_or_else(|| invalid("journal byte count overflow"))?;
            if self.consumed > self.limits.max_total_bytes {
                return Err(invalid("journal exceeds total byte limit"));
            }
            read += count;
        }
        Ok(read)
    }
    fn next(&mut self) -> io::Result<Frame<'_>> {
        let mut length = [0; 4];
        match self.read_part(&mut length)? {
            0 => return Ok(Frame::End),
            4 => {}
            _ => return Ok(Frame::Tail),
        }
        if self.count >= self.limits.max_frames {
            return Err(invalid("journal exceeds frame count limit"));
        }
        let length = u32::from_le_bytes(length) as usize;
        if length == 0 || length > self.limits.max_frame_bytes {
            return Err(invalid("journal exceeds frame byte limit"));
        }
        if length as u64 > self.limits.max_total_bytes.saturating_sub(self.consumed) {
            return Err(invalid("journal exceeds total byte limit"));
        }
        // Keep one reusable frame buffer; memory cannot grow from an unchecked length.
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.resize(length, 0);
        let complete = self.read_part(&mut scratch)? == length;
        self.scratch = scratch;
        if !complete {
            return Ok(Frame::Tail);
        }
        self.count += 1;
        self.valid = self.consumed;
        Ok(Frame::Complete(&self.scratch))
    }
}
