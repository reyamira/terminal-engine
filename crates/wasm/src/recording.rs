//! Portable subset of `interchange::Recording` and asciicast v2.
//! Native snapshots and input events never reach the terminal.
use serde::{Deserialize, Deserializer, de};
use std::time::Duration;

pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_EVENTS: usize = 10_000;
const MAX_SECONDS: u64 = 86_400;
// Repeated large resizes must not turn a small recording into unbounded reflow work.
const MAX_RESIZE_CELLS: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Deserialize)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
    pub cell_width: u32,
    pub cell_height: u32,
}

impl Size {
    fn validate(self) -> Result<(), String> {
        self.validate_grid()?;
        if usize::from(self.columns) * usize::from(self.rows) > 32_768 {
            return Err("terminal dimensions exceed browser replay limits".into());
        }
        Ok(())
    }

    pub fn validate_grid(self) -> Result<(), String> {
        if self.columns == 0
            || self.rows == 0
            || self.columns > 512
            || self.rows > 256
            || self.cell_width > 256
            || self.cell_height > 256
        {
            return Err("terminal dimensions exceed browser limits".into());
        }
        Ok(())
    }
}

pub enum Event {
    Started,
    Output { bytes: Vec<u8> },
    Input { _bytes: serde::de::IgnoredAny },
    Resize { size: Size },
    Exited { code: i32 },
    Stopped,
    Marker { _label: serde::de::IgnoredAny },
}

// Serde's internally tagged enum decoder buffers the entire event before applying
// field limits. Borrow raw fields instead, so large byte arrays stay bounded.
impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct RawEvent<'a> {
            #[serde(rename = "type")]
            kind: String,
            #[serde(borrow)]
            bytes: Option<&'a serde_json::value::RawValue>,
            #[serde(borrow)]
            size: Option<&'a serde_json::value::RawValue>,
            #[serde(borrow)]
            code: Option<&'a serde_json::value::RawValue>,
        }
        let raw = RawEvent::deserialize(deserializer)?;
        let required = |value: Option<&'de serde_json::value::RawValue>, name| {
            value.ok_or_else(|| <D::Error as de::Error>::missing_field(name))
        };
        Ok(match raw.kind.as_str() {
            "started" => Self::Started,
            "output" => Self::Output {
                bytes: bounded_vec::<_, _, MAX_OUTPUT_BYTES>(
                    &mut serde_json::Deserializer::from_str(required(raw.bytes, "bytes")?.get()),
                )
                .map_err(de::Error::custom)?,
            },
            "input" => Self::Input {
                _bytes: de::IgnoredAny,
            },
            "resize" => Self::Resize {
                size: serde_json::from_str(required(raw.size, "size")?.get())
                    .map_err(de::Error::custom)?,
            },
            "exited" => Self::Exited {
                code: serde_json::from_str(required(raw.code, "code")?.get())
                    .map_err(de::Error::custom)?,
            },
            "stopped" => Self::Stopped,
            "marker" => Self::Marker {
                _label: de::IgnoredAny,
            },
            _ => return Err(de::Error::custom("unknown recording event type")),
        })
    }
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
    #[serde(deserialize_with = "bounded_vec::<_, _, MAX_EVENTS>")]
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
        recording.initial_size.validate()?;
        let mut output_bytes = 0;
        let mut previous = Duration::ZERO;
        for line in lines {
            if recording.events.len() >= MAX_EVENTS - 1 {
                return Err("recording event limit exceeded".into());
            }
            // Keep unknown extension payloads inert without allocating a JSON tree.
            let (seconds, code, payload): (f64, String, &serde_json::value::RawValue) =
                serde_json::from_str(line).map_err(|e| e.to_string())?;
            let at = Duration::try_from_secs_f64(seconds).map_err(|e| e.to_string())?;
            if at < previous || at > Duration::from_secs(MAX_SECONDS) {
                return Err("invalid recording time".into());
            }
            previous = at;
            let payload: Option<String> = match code.as_str() {
                "o" | "r" | "x" => {
                    Some(serde_json::from_str(payload.get()).map_err(|e| e.to_string())?)
                }
                _ => None,
            };
            let kind = match code.as_str() {
                "o" => {
                    let bytes = payload.unwrap().into_bytes();
                    output_bytes += bytes.len();
                    if output_bytes > MAX_OUTPUT_BYTES {
                        return Err("recording output limit exceeded".into());
                    }
                    Event::Output { bytes }
                }
                "r" => {
                    let payload = payload.unwrap();
                    let (columns, rows) =
                        payload.split_once('x').ok_or("resize must be COLSxROWS")?;
                    Event::Resize {
                        size: Size {
                            columns: columns.parse().map_err(|_| "invalid columns")?,
                            rows: rows.parse().map_err(|_| "invalid rows")?,
                            ..recording.initial_size
                        },
                    }
                }
                "x" => Event::Exited {
                    code: payload.unwrap().parse().map_err(|_| "invalid exit code")?,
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
        let mut resize_cells = 0;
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
                Event::Resize { size } => {
                    size.validate()?;
                    resize_cells += usize::from(size.columns) * usize::from(size.rows);
                    if resize_cells > MAX_RESIZE_CELLS {
                        return Err("recording resize work limit exceeded".into());
                    }
                }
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

// Enforce array budgets while decoding, not after an arbitrarily large Vec exists.
fn bounded_vec<'de, D, T, const LIMIT: usize>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Visitor<T, const LIMIT: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const LIMIT: usize> de::Visitor<'de> for Visitor<T, LIMIT> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(formatter, "an array with at most {LIMIT} entries")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut values = Vec::new();
            while let Some(value) = sequence.next_element()? {
                if values.len() == LIMIT {
                    return Err(de::Error::custom("recording array limit exceeded"));
                }
                values.push(value);
            }
            Ok(values)
        }
    }
    deserializer.deserialize_seq(Visitor::<T, LIMIT>(std::marker::PhantomData))
}

fn check_file(json: &str) -> Result<(), String> {
    if json.len() > MAX_FILE_BYTES {
        return Err("recording file limit exceeded".into());
    }
    Ok(())
}
