//! Browser replay and render subset, backed by the pinned Ghostty VT library.
//! Accepts portable interchange recording JSON or asciicast v2, never native snapshots.
mod images;
mod live;
mod packed;
mod recording;
mod terminal;

use recording::{Event, Recording};
use std::time::Duration;
use terminal::Terminal;
use wasm_bindgen::prelude::*;

/// Process-free player. Dispose with `free()` when the browser view closes.
#[wasm_bindgen]
pub struct Replay {
    recording: Recording,
    terminal: Terminal,
    next_event: usize,
    position: Duration,
    exit_code: Option<i32>,
}

#[wasm_bindgen]
impl Replay {
    /// Import the JSON representation of `terminal_engine::interchange::Recording`.
    /// Native state, input and metadata are ignored; no host callbacks are installed.
    #[wasm_bindgen(js_name = fromPortableJson)]
    pub fn from_portable_json(json: &str) -> Result<Replay, JsError> {
        Self::new(Recording::portable(json).map_err(|e| JsError::new(&e))?)
    }

    /// Import standard asciicast v2 NDJSON, including resize and exit events.
    #[wasm_bindgen(js_name = fromAsciicast)]
    pub fn from_asciicast(json: &str) -> Result<Replay, JsError> {
        Self::new(Recording::asciicast(json).map_err(|e| JsError::new(&e))?)
    }

    #[wasm_bindgen(getter, js_name = durationMs)]
    pub fn duration_ms(&self) -> f64 {
        self.recording.duration().as_secs_f64() * 1000.0
    }

    /// Seek forward incrementally; backward seeks rebuild from portable output.
    /// Returns a JSON cell frame with resolved RGB colors, Unicode clusters and styles.
    pub fn seek(&mut self, milliseconds: f64) -> Result<String, JsError> {
        if !milliseconds.is_finite() || milliseconds < 0.0 {
            return Err(JsError::new("seek time must be finite and nonnegative"));
        }
        let duration = self.recording.duration();
        // Preserve the exact final timestamp across the lossy JS number conversion.
        let position = if milliseconds >= self.duration_ms() {
            duration
        } else {
            Duration::from_secs_f64(milliseconds / 1000.0).min(duration)
        };
        if position < self.position {
            self.terminal = initial_terminal(&self.recording).map_err(|e| JsError::new(&e))?;
            self.next_event = 0;
            self.exit_code = None;
        }
        while let Some(event) = self
            .recording
            .events
            .get(self.next_event)
            .filter(|event| event.at <= position)
        {
            match &event.kind {
                Event::Output { bytes } => self.terminal.write(bytes),
                Event::Resize { size } => {
                    self.terminal.resize(*size).map_err(|e| JsError::new(&e))?
                }
                Event::Exited { code } => self.exit_code = Some(*code),
                Event::Started | Event::Input { .. } | Event::Stopped | Event::Marker { .. } => {}
            }
            self.next_event += 1;
        }
        self.position = position;
        let frame = self
            .terminal
            .frame(position.as_secs_f64() * 1000.0, self.exit_code)
            .map_err(|e| JsError::new(&e))?;
        serde_json::to_string(&frame).map_err(|e| JsError::new(&e.to_string()))
    }
}

impl Replay {
    fn new(recording: Recording) -> Result<Self, JsError> {
        let terminal = initial_terminal(&recording).map_err(|e| JsError::new(&e))?;
        Ok(Self {
            recording,
            terminal,
            next_event: 0,
            position: Duration::ZERO,
            exit_code: None,
        })
    }
}

fn initial_terminal(recording: &Recording) -> Result<Terminal, String> {
    let mut terminal = Terminal::new(recording.initial_size)?;
    terminal.write(recording.initial_ansi.as_bytes());
    Ok(terminal)
}
