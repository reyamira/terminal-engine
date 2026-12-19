use super::{Data, Event, Sink};
use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use serde::{Serialize, Serializer, ser::SerializeMap};
use std::{
    io::{self, Write},
    time::Instant,
};

/// Incremental engine event recording, not asciicast or a native snapshot.
/// Each JSON line has a version, sequence, signed read/dispatch offset in
/// microseconds, and kind. Byte payloads are standard padded base64. Queued
/// output can predate the writer. The last line may be incomplete on I/O failure.
pub struct JsonLines<W> {
    writer: W,
    epoch: Instant,
}

impl<W: Write> JsonLines<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            epoch: Instant::now(),
        }
    }
}

struct Bytes<'a>(&'a [u8]);
impl Serialize for Bytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&Base64Display::new(self.0, &STANDARD))
    }
}

impl<W: Write> Sink for JsonLines<W> {
    fn event(&mut self, event: Event<'_>) -> io::Result<()> {
        let offset = if event.at >= self.epoch {
            event.at.duration_since(self.epoch).as_micros() as i128
        } else {
            -(self.epoch.duration_since(event.at).as_micros() as i128)
        };
        let mut serializer = serde_json::Serializer::new(&mut self.writer);
        let mut line = serializer.serialize_map(None)?;
        line.serialize_entry("version", &1)?;
        line.serialize_entry("sequence", &event.sequence)?;
        line.serialize_entry("at_us", &offset)?;
        let kind = match event.data {
            Data::Output(_) => "output",
            Data::Images { .. } => "images",
            Data::Input(..) => "input",
            Data::Pointer(_) => "pointer",
            Data::Semantic { .. } => "semantic",
            Data::Delivered(_) => "delivered",
            Data::Reply(_) => "reply",
            Data::Resize(_) => "resize",
            Data::Exit(_) => "exit",
            Data::Drained => "drained",
        };
        line.serialize_entry("kind", kind)?;
        match event.data {
            Data::Images {
                output_sequence,
                images,
            } => {
                line.serialize_entry("output_sequence", &output_sequence)?;
                line.serialize_entry("images", images)?;
            }
            Data::Semantic { kind, data } => {
                line.serialize_entry("semantic", kind)?;
                line.serialize_entry("data", data)?;
            }
            Data::Delivered(count) => line.serialize_entry("bytes", &count)?,
            Data::Pointer(data) => line.serialize_entry("data", data)?,
            Data::Input(origin, bytes) => {
                line.serialize_entry("origin", &origin)?;
                line.serialize_entry("base64", &Bytes(bytes))?;
            }
            Data::Output(bytes) | Data::Reply(bytes) => {
                line.serialize_entry("base64", &Bytes(bytes))?;
            }
            Data::Resize(size) => {
                line.serialize_entry("columns", &size.columns)?;
                line.serialize_entry("rows", &size.rows)?;
                line.serialize_entry("width", &size.width)?;
                line.serialize_entry("height", &size.height)?;
            }
            Data::Exit(status) => line.serialize_entry("termination", &status)?,
            Data::Drained => {}
        }
        line.end()?;
        self.writer.write_all(b"\n")
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}
