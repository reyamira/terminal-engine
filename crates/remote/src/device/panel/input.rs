use crate::{Error, Result};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};

use super::Ui;

const MAX_LINE: usize = 64 * 1024;

pub(super) struct Input {
    reader: BufReader<super::stdin::Reader>,
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    pub closed: bool,
}

impl Input {
    pub fn new() -> Result<Self> {
        #[cfg(unix)]
        let interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        Ok(Self {
            reader: BufReader::new(super::stdin::reader()?),
            #[cfg(unix)]
            interrupt,
            closed: false,
        })
    }

    pub async fn line(&mut self) -> Result<Option<String>> {
        #[cfg(unix)]
        let result = tokio::select! {
            result = bounded_line(&mut self.reader) => result,
            _ = self.interrupt.recv() => Ok(None),
        };
        #[cfg(not(unix))]
        let result = tokio::select! {
            result = bounded_line(&mut self.reader) => result,
            result = tokio::signal::ctrl_c() => {
                result?;
                Ok(None)
            }
        };
        if matches!(&result, Ok(None)) {
            self.closed = true;
        }
        result
    }

    pub async fn ask(&mut self, ui: &Ui, label: &str, default: Option<&str>) -> Result<String> {
        match default {
            Some(value) => ui.prompt(&format!("  {label} [{value}]: "))?,
            None => ui.prompt(&format!("  {label}: "))?,
        }
        let line = self.line().await?.ok_or_else(cancelled)?;
        let line = line.trim();
        if line == ":cancel" {
            return Err(cancelled());
        }
        Ok(if line.is_empty() {
            default.unwrap_or_default().to_owned()
        } else {
            line.to_owned()
        })
    }

    pub async fn yes(&mut self, ui: &Ui, label: &str, default: bool) -> Result<bool> {
        match self
            .ask(ui, label, Some(if default { "yes" } else { "no" }))
            .await?
            .to_ascii_lowercase()
            .as_str()
        {
            "y" | "yes" => Ok(true),
            "n" | "no" => Ok(false),
            _ => Err(Error::Invalid(
                "enter yes or no; no changes were sent".into(),
            )),
        }
    }
}

fn cancelled() -> Error {
    Error::Invalid("command cancelled; no changes were sent".into())
}

// Drain oversized input before returning, so its tail cannot become a command.
async fn bounded_line(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<String>> {
    let mut bytes = Vec::new();
    let mut oversized = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            if oversized {
                return Err(Error::Invalid("input exceeds 64 KiB".into()));
            }
            if bytes.is_empty() {
                return Ok(None);
            }
            break;
        }
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let length = end.map_or(chunk.len(), |index| index + 1);
        if !oversized {
            if bytes.len() + length > MAX_LINE {
                oversized = true;
                bytes.clear();
            } else {
                bytes.extend_from_slice(&chunk[..length]);
            }
        }
        reader.consume(length);
        if end.is_some() {
            break;
        }
    }
    if oversized {
        return Err(Error::Invalid("input exceeds 64 KiB".into()));
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| Error::Invalid("input must be UTF-8".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oversized_input_cannot_execute_its_tail() {
        let mut input = vec![b'x'; MAX_LINE + 1];
        input.extend_from_slice(b"approve somebody\nstatus\n");
        let mut reader = &input[..];
        assert!(bounded_line(&mut reader).await.is_err());
        assert_eq!(
            bounded_line(&mut reader).await.unwrap().as_deref(),
            Some("status")
        );
    }
}
