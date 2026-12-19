use super::{Event, RecordedEvent, Recording, Size};
use crate::{PtySize, Result, validate_size};
use std::time::Duration;

impl Size {
    pub(super) fn from_pty(size: PtySize) -> Result<Self> {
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

    pub(super) fn validate(self) -> Result<()> {
        validate_size(self.columns, self.rows, self.cell_width, self.cell_height)
    }
}

impl Recording {
    pub(crate) fn validate(&self) -> Result<()> {
        if !matches!(self.version, 1..=3) {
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
                Event::OutputWithImages { bytes, images } => {
                    if self.version < 3 || images.is_empty() {
                        return Err(crate::Error::data(
                            "invalid acquired-image recording version",
                        ));
                    }
                    crate::ImageTransfer::validate_all(bytes, images)?;
                }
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
        let mut applied_bytes = first
            .continuation
            .as_ref()
            .map(|state| state.applied_bytes());
        for checkpoint in &self.checkpoints {
            if let Some(continuation) = &checkpoint.continuation {
                continuation.validate()?;
            }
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
                if let (Some(applied), Some(bytes)) =
                    (&mut applied_bytes, event.kind.output_bytes())
                {
                    *applied = applied.checked_add(bytes.len() as u64).ok_or_else(|| {
                        crate::Error::data("recording applied-byte watermark overflow")
                    })?;
                }
            }
            if let (Some(applied), Some(continuation)) = (applied_bytes, &checkpoint.continuation)
                && applied != continuation.applied_bytes()
            {
                return Err(crate::Error::data(
                    "recording checkpoint applied-byte watermark differs",
                ));
            }
            // A legacy prefix can lack continuation metadata. Once a checkpoint
            // supplies a watermark, verify every later checkpoint against it.
            if applied_bytes.is_none() {
                applied_bytes = checkpoint
                    .continuation
                    .as_ref()
                    .map(|state| state.applied_bytes());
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
