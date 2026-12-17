//! JSON byte accounting without allocating another encoded copy.

use std::io::{self, Write};

struct CountBytes(usize);

impl Write for CountBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn json_size(value: &impl serde::Serialize) -> serde_json::Result<usize> {
    let mut counter = CountBytes(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}
