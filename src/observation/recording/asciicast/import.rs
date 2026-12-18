use super::{AsciicastImportOptions, NativeExtension};
use crate::recording::{Checkpoint, Event, RecordedEvent, Recording, Size, apply_event};
use crate::{Result, Session, SessionOptions};
use asciicast_rs::{AsciicastVersioned, v2, v3};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::time::Duration;

#[derive(Deserialize)]
struct NativeHeader {
    #[serde(default, deserialize_with = "deserialize_native_extension")]
    terminal_engine: Option<NativeExtension>,
}

fn deserialize_native_extension<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<NativeExtension>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    NativeExtension::deserialize(deserializer).map(Some)
}

impl Recording {
    /// Import asciicast v1, v2 or v3. Input and native extensions are ignored.
    /// Image file, temporary-file and shared-memory access stay disabled during import and playback.
    pub fn from_asciicast(bytes: &[u8], session_options: SessionOptions) -> Result<Self> {
        Self::from_asciicast_with_options(bytes, session_options, AsciicastImportOptions::default())
    }

    /// Native snapshot trust permits decoding only, never host-resource access from recorded output.
    pub fn from_asciicast_with_options(
        bytes: &[u8],
        session_options: SessionOptions,
        options: AsciicastImportOptions,
    ) -> Result<Self> {
        let cast = AsciicastVersioned::from_slice(bytes).map_err(crate::Error::data)?;
        let (columns, rows, declared_duration) = match &cast {
            AsciicastVersioned::V1(cast) => {
                (cast.header.width, cast.header.height, cast.header.duration)
            }
            AsciicastVersioned::V2(cast) => {
                (cast.header.width, cast.header.height, cast.header.duration)
            }
            AsciicastVersioned::V3(cast) => (cast.header.term.cols, cast.header.term.rows, None),
        };
        let size = Size {
            columns: u32::from(columns),
            rows: u32::from(rows),
            cell_width: session_options.cell_width,
            cell_height: session_options.cell_height,
        };
        size.validate()?;
        let extension =
            if options.trust_native_snapshot && !matches!(&cast, AsciicastVersioned::V1(_)) {
                let line = bytes
                    .split(|byte| *byte == b'\n')
                    .find(|line| !line.iter().all(u8::is_ascii_whitespace))
                    .ok_or_else(|| crate::Error::data("missing asciicast header"))?;
                serde_json::from_slice::<NativeHeader>(line)?.terminal_engine
            } else {
                None
            };
        let mut builder = ImportBuilder::new(size, session_options, options, extension)?;
        match cast {
            AsciicastVersioned::V1(cast) => {
                let mut at = Duration::ZERO;
                for event in cast.events {
                    at = at
                        .checked_add(seconds(event.delay)?)
                        .ok_or_else(|| crate::Error::data("asciicast timestamp overflow"))?;
                    builder.event(
                        at,
                        Some(Event::Output {
                            bytes: event.data.into_bytes(),
                        }),
                    )?;
                }
            }
            AsciicastVersioned::V2(cast) => {
                for event in cast.events {
                    let kind = match event.payload {
                        v2::EventPayload::Output(text) => Some(Event::Output {
                            bytes: text.into_bytes(),
                        }),
                        v2::EventPayload::Input(text) => Some(Event::Input {
                            bytes: text.into_bytes(),
                        }),
                        v2::EventPayload::Resize(size) => {
                            Some(builder.resize(size.cols, size.rows))
                        }
                        v2::EventPayload::Marker(label) => Some(Event::Marker { label }),
                        v2::EventPayload::Unknown { code, data } if code == "x" => {
                            let code = data
                                .as_str()
                                .ok_or_else(|| {
                                    crate::Error::data("asciicast exit status must be a string")
                                })?
                                .parse::<i32>()
                                .map_err(crate::Error::data)?;
                            Some(Event::Exited { code })
                        }
                        _ => None,
                    };
                    builder.event(seconds(event.time)?, kind)?;
                }
            }
            AsciicastVersioned::V3(cast) => {
                let mut at = Duration::ZERO;
                for event in cast.events {
                    at = at
                        .checked_add(seconds(event.interval)?)
                        .ok_or_else(|| crate::Error::data("asciicast timestamp overflow"))?;
                    let kind = match event.payload {
                        v3::EventPayload::Output(text) => Some(Event::Output {
                            bytes: text.into_bytes(),
                        }),
                        v3::EventPayload::Input(text) => Some(Event::Input {
                            bytes: text.into_bytes(),
                        }),
                        v3::EventPayload::Resize(size) => {
                            Some(builder.resize(size.cols, size.rows))
                        }
                        v3::EventPayload::Marker(label) => Some(Event::Marker { label }),
                        v3::EventPayload::Exit(status) => Some(Event::Exited {
                            code: status.code(),
                        }),
                        _ => None,
                    };
                    builder.event(at, kind)?;
                }
            }
        }
        builder.finish(declared_duration.map(seconds).transpose()?)
    }
}

fn seconds(value: f64) -> Result<Duration> {
    Duration::try_from_secs_f64(value).map_err(crate::Error::data)
}

struct ImportBuilder {
    session: Session,
    options: AsciicastImportOptions,
    recording: Recording,
    last_time: Duration,
    skipped_bootstrap: usize,
    exit_code: Option<i32>,
}

impl ImportBuilder {
    fn new(
        mut size: Size,
        mut session_options: SessionOptions,
        options: AsciicastImportOptions,
        extension: Option<NativeExtension>,
    ) -> Result<Self> {
        session_options.restrict_replay_host_resources();
        session_options.columns = size.columns;
        session_options.rows = size.rows;
        let (mut session, skipped_bootstrap, initial_viewport_row, initial_continuation) =
            if let Some(extension) = extension {
                extension.size.validate()?;
                if extension.size.columns != size.columns
                    || extension.size.rows != size.rows
                    || extension.bootstrap_events != 1
                {
                    return Err(crate::Error::data(
                        "native asciicast extension does not match its header",
                    ));
                }
                size = extension.size;
                let snapshot = STANDARD
                    .decode(extension.snapshot)
                    .map_err(crate::Error::data)?;
                let session = match &extension.continuation {
                    Some(continuation) => Session::restore_with_continuation(
                        &snapshot,
                        continuation,
                        session_options,
                    )?,
                    None => Session::restore(&snapshot, session_options)?,
                };
                let info = session.info();
                if info.columns != size.columns
                    || info.rows != size.rows
                    || info.cell_width != size.cell_width
                    || info.cell_height != size.cell_height
                {
                    return Err(crate::Error::data(
                        "native asciicast snapshot does not match its geometry",
                    ));
                }
                (
                    session,
                    extension.bootstrap_events,
                    extension.initial_viewport_row,
                    extension.continuation,
                )
            } else {
                (Session::replay(session_options)?, 0, None, None)
            };
        let snapshot = session.snapshot()?;
        let continuation = Some(match initial_continuation {
            Some(continuation) => continuation,
            None => session.checkpoint_continuation()?,
        });
        Ok(Self {
            session,
            options,
            last_time: Duration::ZERO,
            skipped_bootstrap,
            exit_code: None,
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
                    snapshot,
                    continuation,
                    exit_code: None,
                }],
            },
        })
    }

    fn resize(&self, columns: u16, rows: u16) -> Event {
        Event::Resize {
            size: Size {
                columns: u32::from(columns),
                rows: u32::from(rows),
                cell_width: self.recording.size.cell_width,
                cell_height: self.recording.size.cell_height,
            },
        }
    }

    fn event(&mut self, at: Duration, kind: Option<Event>) -> Result<()> {
        if at < self.last_time {
            return Err(crate::Error::data(
                "asciicast event times must be monotonic",
            ));
        }
        self.last_time = at;
        if self.skipped_bootstrap != 0 {
            if at != Duration::ZERO || !matches!(kind, Some(Event::Output { .. })) {
                return Err(
                    "native asciicast extension requires an initial output bootstrap".into(),
                );
            }
            self.skipped_bootstrap -= 1;
            return Ok(());
        }
        let Some(kind) = kind else {
            return Ok(());
        };
        if matches!(&kind, Event::Input { .. }) && !self.options.record_input {
            return Ok(());
        }
        let mutation = matches!(&kind, Event::Output { .. } | Event::Resize { .. });
        apply_event(&mut self.session, &kind, &mut self.exit_code)?;
        self.recording.events.push(RecordedEvent { at, kind });
        if mutation
            && at.saturating_sub(self.recording.checkpoints.last().unwrap().at)
                >= self.options.checkpoint_interval
        {
            self.recording.checkpoints.push(Checkpoint {
                at,
                event_index: self.recording.events.len(),
                snapshot: self.session.snapshot()?,
                continuation: Some(self.session.checkpoint_continuation()?),
                exit_code: self.exit_code,
            });
        }
        Ok(())
    }

    fn finish(mut self, duration: Option<Duration>) -> Result<Recording> {
        if self.skipped_bootstrap != 0 {
            return Err(crate::Error::data(
                "missing native asciicast output bootstrap",
            ));
        }
        let at = duration.unwrap_or(self.last_time).max(self.last_time);
        self.recording.events.push(RecordedEvent {
            at,
            kind: Event::Stopped,
        });
        self.recording.validate()?;
        Ok(self.recording)
    }
}
