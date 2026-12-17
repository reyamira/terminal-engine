use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use terminal_engine_bindings::{Event, EventListener};

pub struct Output {
    limit: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    events: VecDeque<(u64, Event)>,
    bytes: usize,
    overflowed: bool,
}

impl Output {
    pub fn new(limit: u32) -> Arc<Self> {
        Arc::new(Self {
            limit: limit as usize,
            state: Mutex::new(State::default()),
        })
    }

    pub fn take(&self) -> Result<Vec<OutputEvent>> {
        let mut state = self.state.lock().unwrap();
        if state.overflowed {
            return Err(Error::new(
                Status::GenericFailure,
                "OUTPUT_OVERFLOW: raw event retention exceeded; the terminal state remains usable",
            ));
        }
        let events = std::mem::take(&mut state.events);
        state.bytes = 0;
        drop(state);
        Ok(events
            .into_iter()
            .map(|(sequence, event)| {
                let mut value = OutputEvent {
                    sequence: sequence.into(),
                    kind: String::new(),
                    bytes: None,
                    columns: None,
                    rows: None,
                    exit_code: None,
                };
                match event {
                    Event::Output { bytes } => {
                        value.kind = "output".into();
                        value.bytes = Some(bytes.into());
                    }
                    Event::Resize { columns, rows } => {
                        value.kind = "resize".into();
                        value.columns = Some(columns);
                        value.rows = Some(rows);
                    }
                    Event::Exit { code } => {
                        value.kind = "exit".into();
                        value.exit_code = Some(code);
                    }
                    Event::Drained => value.kind = "drained".into(),
                }
                value
            })
            .collect())
    }
}

pub struct Listener(pub Arc<Output>);

impl EventListener for Listener {
    fn on_event(&self, sequence: u64, event: Event) {
        let mut state = self.0.state.lock().unwrap();
        if state.overflowed {
            return;
        }
        let bytes = match &event {
            Event::Output { bytes } => bytes.len(),
            _ => 0,
        };
        if bytes > self.0.limit.saturating_sub(state.bytes) || state.events.len() >= 4096 {
            state.overflowed = true;
            state.events.clear();
            state.bytes = 0;
            return;
        }
        state.bytes += bytes;
        state.events.push_back((sequence, event));
    }
}

#[napi(object)]
pub struct OutputEvent {
    pub sequence: BigInt,
    pub kind: String,
    pub bytes: Option<Buffer>,
    pub columns: Option<u32>,
    pub rows: Option<u32>,
    pub exit_code: Option<i32>,
}
