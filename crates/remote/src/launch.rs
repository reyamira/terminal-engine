use crate::{Error, Host, Launch, Result};
use std::process::Command;
use terminal_engine::{SessionOptions, document};

/// Host configuration shared by the standalone listener and the device service.
/// Only the local operator selects commands and opts into output capture.
#[derive(Default)]
pub struct Capture {
    pub history: bool,
    pub recording: bool,
}

impl Capture {
    /// Resolve local launch policy before starting any processes.
    pub fn launches(&self, commands: &[Vec<String>]) -> Result<Vec<Launch>> {
        let mut launches = Vec::with_capacity(commands.len());
        for argv in commands {
            let (program, args) = argv
                .split_first()
                .ok_or_else(|| Error::Invalid("empty command".into()))?;
            let mut command = Command::new(program);
            command.args(args);
            launches.push(Launch {
                command,
                options: {
                    let mut options: SessionOptions = Default::default();
                    options.event_retention = Some(256);
                    options.scrollback_max_bytes = Some(8 << 20);
                    options.image_storage_limit = 4 << 20;
                    options
                },
                history: self.history.then(document::Options::default),
            });
        }
        Ok(launches)
    }
}

impl Host {
    pub fn from_commands(commands: &[Vec<String>], capture: Capture) -> Result<Self> {
        let launches = capture.launches(commands)?;
        if capture.recording {
            Self::with_recording(launches)
        } else {
            Self::new(launches)
        }
    }
}
