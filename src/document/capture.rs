use super::{Document, Output, Screen, Unavailable};
use crate::Result;
use libghostty_vt::{
    Terminal,
    fmt::{Format, Formatter},
    selection::Selection,
};
use std::io::{self, Write};

struct BoundedWriter {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl BoundedWriter {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            self.exceeded = true;
            return Err(io::Error::other("document capture limit"));
        }
        self.bytes
            .try_reserve_exact(bytes.len())
            .map_err(io::Error::other)?;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn text<'t>(
    term: &'t Terminal<'_, '_>,
    selection: Selection<'t>,
    limit: usize,
) -> Result<Output> {
    let mut formatter = Formatter::new(term)?;
    formatter
        .set_format(Format::Plain)?
        .set_trim(true)?
        .set_unwrap(true)?
        .set_selection(Some(selection))?;
    let mut writer = BoundedWriter::new(limit);
    // The writer never calls terminal APIs.
    let result = unsafe { formatter.format_write(&mut writer) };
    if writer.exceeded {
        return Ok(Output::Unavailable(Unavailable::Capacity));
    }
    result?;
    Ok(Output::Available(String::from_utf8(writer.bytes)?))
}

impl Document {
    /// Run outside native callbacks, before the next stream bytes can mutate cells.
    pub(crate) fn capture_screen(&mut self, term: &mut Terminal<'_, '_>) {
        let Some(reference) = self.pending_screen.take() else {
            return;
        };
        let Some(command) = self
            .commands
            .back()
            .filter(|command| command.reference == reference)
        else {
            return;
        };
        let mut writer = BoundedWriter::new(self.options.max_bytes - command.bytes());
        let result = term.encode_snapshot(&mut writer);
        let screen = if writer.exceeded {
            Screen::Unavailable(Unavailable::Capacity)
        } else if result.is_err() {
            Screen::Unavailable(Unavailable::CaptureFailed)
        } else {
            Screen::Snapshot(writer.bytes)
        };
        let bytes = match &screen {
            Screen::Snapshot(bytes) => bytes.len(),
            _ => 0,
        };
        while self.retained_bytes > self.options.max_bytes - bytes {
            self.evict();
        }
        if let Some(command) = self
            .commands
            .back_mut()
            .filter(|command| command.reference == reference)
        {
            command.screen = screen;
            self.retained_bytes += bytes;
        }
        self.notify();
    }
}
