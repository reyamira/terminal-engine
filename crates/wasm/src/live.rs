use crate::{recording::Size, terminal::Terminal};
use js_sys::Uint8Array;
use wasm_bindgen::prelude::*;

/// A process-free VT for an ordered stream of host output.
#[wasm_bindgen]
pub struct LiveTerminal {
    terminal: Terminal,
    scratch: Vec<u8>,
}

fn dimension(value: f64) -> Result<u16, JsError> {
    if value.fract() != 0.0 || !(1.0..=u16::MAX as f64).contains(&value) {
        return Err(JsError::new("expected a positive integer dimension"));
    }
    Ok(value as u16)
}

fn size(columns: f64, rows: f64) -> Result<Size, JsError> {
    Ok(Size {
        columns: dimension(columns)?,
        rows: dimension(rows)?,
        cell_width: 0,
        cell_height: 0,
    })
}

#[wasm_bindgen]
impl LiveTerminal {
    #[wasm_bindgen(constructor)]
    pub fn new(columns: f64, rows: f64) -> Result<LiveTerminal, JsError> {
        Ok(Self {
            terminal: Terminal::new(size(columns, rows)?).map_err(|e| JsError::new(&e))?,
            scratch: Vec::new(),
        })
    }

    /// Check the JS buffer before copying it into WebAssembly memory.
    pub fn feed(&mut self, output: &Uint8Array) -> Result<(), JsError> {
        let len = output.length() as usize;
        if len > 64 * 1024 {
            return Err(JsError::new("output chunk exceeds 64 KiB"));
        }
        self.scratch.resize(len, 0);
        output.copy_to(&mut self.scratch);
        self.terminal.write(&self.scratch);
        Ok(())
    }

    pub fn resize(&mut self, columns: f64, rows: f64) -> Result<(), JsError> {
        self.terminal
            .resize(size(columns, rows)?)
            .map_err(|e| JsError::new(&e))
    }

    pub fn frame(&mut self) -> Result<String, JsError> {
        let frame = self
            .terminal
            .frame(0.0, None)
            .map_err(|e| JsError::new(&e))?;
        serde_json::to_string(&frame).map_err(|e| JsError::new(&e.to_string()))
    }
}
