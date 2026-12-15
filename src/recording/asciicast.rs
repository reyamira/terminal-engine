use super::playback::apply_event;
use super::{Checkpoint, Event, RecordedEvent, Recording, Size};
use crate::{Result, Session, SessionOptions};
use asciicast_rs::{AsciicastVersioned, v2, v3};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use libghostty_vt::{
    fmt::{Extras, Format, Formatter},
    point::{Coordinate, Point},
    screen::Screen,
    snapshot::Decoder,
    terminal::ScrollViewport,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{io::Write, time::Duration};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AsciicastVersion {
    #[default]
    V2,
    V3,
}

#[derive(Clone, Debug, Default)]
pub struct AsciicastExportOptions {
    pub version: AsciicastVersion,
    /// Disclose explicitly recorded input in the exported file. Disabled by default.
    pub include_input: bool,
    /// Include complete initial native state, including hidden history and images.
    /// Enable only when that information may be disclosed to the file's recipients.
    pub include_native_snapshot: bool,
}

#[derive(Clone, Debug)]
pub struct AsciicastImportOptions {
    /// Retain input events as metadata. They never enter the playback terminal.
    pub record_input: bool,
    pub checkpoint_interval: Duration,
    /// Decode the native extension only when the file comes from a trusted source.
    /// Standard imports ignore it completely and use the portable ANSI bootstrap.
    pub trust_native_snapshot: bool,
}

impl Default for AsciicastImportOptions {
    fn default() -> Self {
        Self {
            record_input: false,
            checkpoint_interval: Duration::from_secs(5),
            trust_native_snapshot: false,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct NativeExtension {
    snapshot: String,
    size: Size,
    bootstrap_events: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial_viewport_row: Option<usize>,
}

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
    /// Export asciicast v2 without input or hidden native state.
    /// Only the initial visible viewport is emitted as ANSI at time zero.
    /// A scrolled viewport is a static view with its cursor hidden; subsequent output
    /// cannot retain the original active-screen layout without disclosing hidden text.
    /// Portable ANSI cannot represent inactive screens, images, or parser continuation.
    /// Invalid UTF-8 returns an error instead of replacing recorded bytes.
    pub fn to_asciicast(&self) -> Result<String> {
        self.to_asciicast_with_options(AsciicastExportOptions::default())
    }

    pub fn to_asciicast_with_options(&self, options: AsciicastExportOptions) -> Result<String> {
        let mut bytes = Vec::new();
        self.write_asciicast(&mut bytes, options)?;
        String::from_utf8(bytes).map_err(crate::Error::from)
    }

    /// Write newline-delimited JSON. A writer failure can leave partial output.
    /// V2 stores exit status in an `x` extension, standardized by v3.
    pub fn write_asciicast(
        &self,
        writer: &mut impl Write,
        options: AsciicastExportOptions,
    ) -> Result<()> {
        self.validate()?;
        let initial_snapshot = self.checkpoints[0].snapshot();
        let bootstrap = initial_ansi(initial_snapshot, self.initial_viewport_row)?;
        let mut header = match options.version {
            AsciicastVersion::V2 => {
                json!({"version":2,"width":self.size.columns,"height":self.size.rows,"duration":self.duration().as_secs_f64()})
            }
            AsciicastVersion::V3 => {
                json!({"version":3,"term":{"cols":self.size.columns,"rows":self.size.rows}})
            }
        };
        if options.include_native_snapshot {
            header["terminal_engine"] = serde_json::to_value(NativeExtension {
                snapshot: STANDARD.encode(initial_snapshot),
                size: self.size,
                bootstrap_events: 1,
                initial_viewport_row: self.initial_viewport_row,
            })?;
        }
        write_json_line(writer, &header)?;
        let mut stream = CastWriter {
            writer,
            version: options.version,
            previous: Duration::ZERO,
        };
        stream.event(Duration::ZERO, "o", &bootstrap)?;
        let mut output = Utf8Stream::default();
        let mut input = Utf8Stream::default();
        for event in &self.events {
            match &event.kind {
                Event::Output { bytes } => output.write(bytes, event.at, "o", &mut stream)?,
                Event::Input { bytes } if options.include_input => {
                    input.write(bytes, event.at, "i", &mut stream)?
                }
                Event::Resize { size } => {
                    stream.event(event.at, "r", &format!("{}x{}", size.columns, size.rows))?
                }
                Event::Exited { code } => stream.event(event.at, "x", &code.to_string())?,
                Event::Marker { label } => stream.event(event.at, "m", label)?,
                Event::Stopped => stream.event(event.at, "terminal-engine-stop", "")?,
                Event::Started | Event::Input { .. } => {}
            }
        }
        if !output.pending.is_empty() || !input.pending.is_empty() {
            return Err(crate::Error::data(
                "asciicast cannot represent an unfinished UTF-8 codepoint; use native recording JSON",
            ));
        }
        Ok(())
    }

    /// Import asciicast v1, v2 or v3. Input and native extensions are ignored.
    /// Caller-supplied terminal policy remains in force while output is parsed.
    pub fn from_asciicast(bytes: &[u8], session_options: SessionOptions) -> Result<Self> {
        Self::from_asciicast_with_options(bytes, session_options, AsciicastImportOptions::default())
    }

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

fn write_json_line(writer: &mut impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n").map_err(crate::Error::from)
}

struct CastWriter<'a, W: Write> {
    writer: &'a mut W,
    version: AsciicastVersion,
    previous: Duration,
}

impl<W: Write> CastWriter<'_, W> {
    fn event(&mut self, at: Duration, code: &str, data: &str) -> Result<()> {
        let time = match self.version {
            AsciicastVersion::V2 => at,
            AsciicastVersion::V3 => at.saturating_sub(self.previous),
        };
        write_json_line(self.writer, &(time.as_secs_f64(), code, data))?;
        self.previous = at;
        Ok(())
    }
}

#[derive(Default)]
struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    fn write(
        &mut self,
        mut bytes: &[u8],
        at: Duration,
        code: &str,
        stream: &mut CastWriter<'_, impl Write>,
    ) -> Result<()> {
        while !self.pending.is_empty() && !bytes.is_empty() {
            self.pending.push(bytes[0]);
            bytes = &bytes[1..];
            match std::str::from_utf8(&self.pending) {
                Ok(text) => {
                    stream.event(at, code, text)?;
                    self.pending.clear();
                }
                Err(error) if error.error_len().is_none() => {}
                Err(_) => {
                    return Err(
                        "asciicast requires UTF-8; use native recording JSON for arbitrary bytes"
                            .into(),
                    );
                }
            }
        }
        if bytes.is_empty() {
            return Ok(());
        }
        Self::write_prefix(bytes, &mut self.pending, at, code, stream)
    }

    fn write_prefix(
        bytes: &[u8],
        pending: &mut Vec<u8>,
        at: Duration,
        code: &str,
        stream: &mut CastWriter<'_, impl Write>,
    ) -> Result<()> {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                if !text.is_empty() {
                    stream.event(at, code, text)
                } else {
                    Ok(())
                }
            }
            Err(error) if error.error_len().is_none() => {
                let valid_len = error.valid_up_to();
                if valid_len != 0 {
                    stream.event(
                        at,
                        code,
                        std::str::from_utf8(&bytes[..valid_len]).map_err(crate::Error::data)?,
                    )?;
                }
                pending.extend_from_slice(&bytes[valid_len..]);
                Ok(())
            }
            Err(_) => Err(
                "asciicast requires UTF-8; use native recording JSON for arbitrary bytes".into(),
            ),
        }
    }
}

fn initial_ansi(snapshot: &[u8], initial_viewport_row: Option<usize>) -> Result<String> {
    let mut decoder = Decoder::new_buf(snapshot)?;
    decoder.set_retain_continuation(true)?;
    let mut terminal = decoder.decode().map_err(crate::Error::data)?;
    if let Some(row) = initial_viewport_row {
        if row > terminal.scrollback_rows()? {
            return Err(crate::Error::data(
                "initial viewport is outside the native snapshot",
            ));
        }
        terminal.scroll_viewport(ScrollViewport::Row(row))?;
    }
    let viewport_active = terminal.viewport_active()?;
    let columns = terminal.cols()?;
    let rows = terminal.rows()?;
    let start = terminal.grid_ref(Point::Viewport(Coordinate { x: 0, y: 0 }))?;
    let end = terminal.grid_ref(Point::Viewport(Coordinate {
        x: columns - 1,
        y: u32::from(rows - 1),
    }))?;
    let mut formatter = Formatter::new(&terminal)?;
    formatter.set_format(Format::Vt)?;
    formatter.set_trim(false)?;
    formatter.set_selection(Some(terminal.select(start, end, false)))?;
    // Cursor extras can reprint the active cursor cell to restore a pending wrap.
    // That cell may be outside a scrolled viewport. Cursor hyperlinks and PWD
    // can also disclose text that is not present in any visible cell.
    let extras = if viewport_active {
        Extras::ALL & !(Extras::PWD | Extras::HYPERLINK)
    } else {
        Extras::PALETTE
    };
    formatter.set_extras(extras)?;
    let bytes = formatter.format_alloc(None)?;
    let text = std::str::from_utf8(&bytes).map_err(crate::Error::data)?;
    let mut ansi = String::from("\x1bc");
    if terminal.active_screen()? == Screen::Alternate {
        ansi.push_str("\x1b[?1049h");
    }
    ansi.push_str(text);
    if !viewport_active {
        ansi.push_str("\x1b[?25l");
    }
    Ok(ansi)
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
        session_options.columns = size.columns;
        session_options.rows = size.rows;
        let (mut session, skipped_bootstrap, initial_viewport_row) =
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
                let session = Session::restore(&snapshot, session_options)?;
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
                )
            } else {
                (Session::replay(session_options)?, 0, None)
            };
        let snapshot = session.snapshot()?;
        Ok(Self {
            session,
            options,
            last_time: Duration::ZERO,
            skipped_bootstrap,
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
                    snapshot,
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
