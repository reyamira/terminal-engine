use super::export::CastWriter;
use crate::Result;
use std::{io::Write, time::Duration};

#[derive(Default)]
pub(super) struct Utf8Stream {
    pub(super) pending: Vec<u8>,
}

impl Utf8Stream {
    pub(super) fn write(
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
