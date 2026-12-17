//! Portable subset of `interchange::Recording` and asciicast v2.
//! Native snapshots and input events never reach the terminal.
use serde::Deserialize;
use std::time::Duration;

pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_EVENTS: usize = 10_000;
const MAX_SECONDS: u64 = 86_400;

#[derive(Clone, Copy, Deserialize)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
    pub cell_width: u32,
    pub cell_height: u32,
}

impl Size {
    pub fn validate(self) -> Result<(), String> {
        if self.columns == 0
            || self.rows == 0
            || self.columns > 512
            || self.rows > 256
            || usize::from(self.columns) * usize::from(self.rows) > 32_768
            || self.cell_width > 256
            || self.cell_height > 256
        {
            return Err("terminal dimensions exceed browser limits".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Started,
    Output {
        bytes: Vec<u8>,
    },
    Input {
        #[serde(rename = "bytes")]
        _bytes: serde::de::IgnoredAny,
    },
    Resize {
        size: Size,
    },
    Exited {
        code: i32,
    },
    Stopped,
    Marker {
        #[serde(rename = "label")]
        _label: serde::de::IgnoredAny,
    },
}

#[derive(Deserialize)]
pub struct RecordedEvent {
    pub at: Duration,
    pub kind: Event,
}

#[derive(Deserialize)]
pub struct Recording {
    pub initial_size: Size,
    pub initial_ansi: String,
    pub events: Vec<RecordedEvent>,
}

impl Recording {
    pub fn portable(json: &str) -> Result<Self, String> {
        check_file(json)?;
        // Unknown fields include native_initial: serde skips, never restores it.
        let recording: Self = serde_json::from_str(json).map_err(|e| e.to_string())?;
        recording.validate()?;
        Ok(recording)
    }

    pub fn asciicast(json: &str) -> Result<Self, String> {
        check_file(json)?;
        #[derive(Deserialize)]
        struct Header {
            version: u8,
            width: u16,
            height: u16,
        }
        let mut lines = json.lines().filter(|line| !line.trim().is_empty());
        let header: Header = serde_json::from_str(lines.next().ok_or("missing asciicast header")?)
            .map_err(|e| e.to_string())?;
        if header.version != 2 {
            return Err("only asciicast version 2 is supported".into());
        }
        let mut recording = Self {
            initial_size: Size {
                columns: header.width,
                rows: header.height,
                cell_width: 10,
                cell_height: 20,
            },
            initial_ansi: String::new(),
            events: vec![RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Started,
            }],
        };
        let mut previous = Duration::ZERO;
        for line in lines {
            if recording.events.len() >= MAX_EVENTS - 1 {
                return Err("recording event limit exceeded".into());
            }
            let (seconds, code, payload): (f64, String, serde_json::Value) =
                serde_json::from_str(line).map_err(|e| e.to_string())?;
            let at = Duration::try_from_secs_f64(seconds).map_err(|e| e.to_string())?;
            if at < previous || at > Duration::from_secs(MAX_SECONDS) {
                return Err("invalid recording time".into());
            }
            previous = at;
            let kind = match code.as_str() {
                "o" => Event::Output {
                    bytes: payload
                        .as_str()
                        .ok_or("output must be a string")?
                        .as_bytes()
                        .to_vec(),
                },
                "r" => {
                    let (columns, rows) = payload
                        .as_str()
                        .ok_or("resize must be a string")?
                        .split_once('x')
                        .ok_or("resize must be COLSxROWS")?;
                    Event::Resize {
                        size: Size {
                            columns: columns.parse().map_err(|_| "invalid columns")?,
                            rows: rows.parse().map_err(|_| "invalid rows")?,
                            ..recording.initial_size
                        },
                    }
                }
                "x" => Event::Exited {
                    code: payload
                        .as_str()
                        .ok_or("exit must be a string")?
                        .parse()
                        .map_err(|_| "invalid exit code")?,
                },
                // Input, markers and unknown extensions are inert data.
                _ => Event::Marker {
                    _label: serde::de::IgnoredAny,
                },
            };
            recording.events.push(RecordedEvent { at, kind });
        }
        recording.events.push(RecordedEvent {
            at: previous,
            kind: Event::Stopped,
        });
        recording.validate()?;
        Ok(recording)
    }

    pub fn duration(&self) -> Duration {
        self.events.last().map_or(Duration::ZERO, |event| event.at)
    }

    fn validate(&self) -> Result<(), String> {
        self.initial_size.validate()?;
        if self.events.len() > MAX_EVENTS || self.duration() > Duration::from_secs(MAX_SECONDS) {
            return Err("recording limit exceeded".into());
        }
        if !matches!(
            self.events.first(),
            Some(RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Started
            })
        ) || !matches!(
            self.events.last().map(|event| &event.kind),
            Some(Event::Stopped)
        ) {
            return Err("recording must start at zero and end with stop".into());
        }
        let mut previous = Duration::ZERO;
        let mut bytes = self.initial_ansi.len();
        for (index, event) in self.events.iter().enumerate() {
            if event.at < previous {
                return Err("recording time must be monotonic".into());
            }
            match &event.kind {
                Event::Started if index != 0 => return Err("duplicate recording start".into()),
                Event::Stopped if index + 1 != self.events.len() => {
                    return Err("events follow stop".into());
                }
                Event::Output { bytes: output } => bytes += output.len(),
                Event::Resize { size } => size.validate()?,
                _ => {}
            }
            previous = event.at;
        }
        if bytes > MAX_OUTPUT_BYTES {
            return Err("recording output limit exceeded".into());
        }
        Ok(())
    }
}

fn check_file(json: &str) -> Result<(), String> {
    if json.len() > MAX_FILE_BYTES {
        return Err("recording file limit exceeded".into());
    }
    Ok(())
}
