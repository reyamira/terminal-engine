use super::utf8::Utf8Stream;
use super::{AsciicastExportOptions, AsciicastVersion, NativeExtension};
use crate::Result;
use crate::recording::{Event, Recording};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use libghostty_vt::{
    fmt::{Extras, Format, Formatter},
    point::{Coordinate, Point},
    screen::Screen,
    snapshot::Decoder,
    terminal::ScrollViewport,
};
use serde::Serialize;
use serde_json::json;
use std::{io::Write, time::Duration};

impl Recording {
    /// Visible initial viewport only; no hidden history, images, or continuation.
    pub(crate) fn initial_ansi(&self) -> Result<String> {
        self.validate()?;
        initial_ansi(self.checkpoints[0].snapshot(), self.initial_viewport_row)
    }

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
        let bootstrap = self.initial_ansi()?;
        let initial_snapshot = self.checkpoints[0].snapshot();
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
                continuation: self.checkpoints[0].continuation.clone(),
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
                Event::Output { bytes } | Event::OutputWithImages { bytes, .. } => {
                    output.write(bytes, event.at, "o", &mut stream)?
                }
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
}

fn write_json_line(writer: &mut impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n").map_err(crate::Error::from)
}

pub(super) struct CastWriter<'a, W: Write> {
    writer: &'a mut W,
    version: AsciicastVersion,
    previous: Duration,
}

impl<W: Write> CastWriter<'_, W> {
    pub(super) fn event(&mut self, at: Duration, code: &str, data: &str) -> Result<()> {
        let time = match self.version {
            AsciicastVersion::V2 => at,
            AsciicastVersion::V3 => at.saturating_sub(self.previous),
        };
        write_json_line(self.writer, &(time.as_secs_f64(), code, data))?;
        self.previous = at;
        Ok(())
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
