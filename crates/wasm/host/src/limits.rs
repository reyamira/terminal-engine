use anyhow::{Result, ensure};
use serde::Serialize;

/// Resource bounds shared by the PTY owner and every attached browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_peers: usize,
    pub max_pending_inputs: usize,
    pub max_receipts: usize,
    pub max_message_bytes: usize,
    pub max_input_bytes: usize,
    pub max_columns: u16,
    pub max_rows: u16,
    pub graphics_storage_bytes: usize,
    pub graphics_inline_bytes: usize,
    pub max_image_edge: u32,
    pub max_graphics_placements: usize,
    pub max_viewport_pixels: usize,
    pub max_frame_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_peers: 8,
            max_pending_inputs: crate::MAX_PENDING_INPUTS,
            max_receipts: crate::MAX_RECEIPTS,
            max_message_bytes: crate::MAX_MESSAGE_BYTES,
            max_input_bytes: crate::MAX_INPUT_BYTES,
            max_columns: 240,
            max_rows: 120,
            graphics_storage_bytes: 8 * 1024 * 1024,
            graphics_inline_bytes: 8 * 1024 * 1024,
            max_image_edge: 2048,
            max_graphics_placements: 128,
            max_viewport_pixels: 4 * 1024 * 1024,
            max_frame_bytes: 16 * 1024 * 1024,
        }
    }
}

impl Limits {
    pub fn validate(&self) -> Result<()> {
        for (name, value, minimum, maximum) in [
            ("max_peers", self.max_peers, 1, 128),
            ("max_pending_inputs", self.max_pending_inputs, 1, 1024),
            ("max_receipts", self.max_receipts, 1, 65536),
            (
                "max_message_bytes",
                self.max_message_bytes,
                256,
                4 * 1024 * 1024,
            ),
            ("max_input_bytes", self.max_input_bytes, 1, 1024 * 1024),
            ("max_columns", usize::from(self.max_columns), 1, 512),
            ("max_rows", usize::from(self.max_rows), 1, 256),
            (
                "graphics_storage_bytes",
                self.graphics_storage_bytes,
                1,
                256 * 1024 * 1024,
            ),
            (
                "graphics_inline_bytes",
                self.graphics_inline_bytes,
                0,
                32 * 1024 * 1024,
            ),
            ("max_image_edge", self.max_image_edge as usize, 1, 8192),
            (
                "max_graphics_placements",
                self.max_graphics_placements,
                0,
                1024,
            ),
            (
                "max_viewport_pixels",
                self.max_viewport_pixels,
                1,
                16 * 1024 * 1024,
            ),
            (
                "max_frame_bytes",
                self.max_frame_bytes,
                1024,
                64 * 1024 * 1024,
            ),
        ] {
            ensure!(
                (minimum..=maximum).contains(&value),
                "{name} must be between {minimum} and {maximum}"
            );
        }
        ensure!(
            self.max_input_bytes <= self.max_message_bytes,
            "input bytes exceed message bytes"
        );
        ensure!(
            self.max_pending_inputs <= self.max_receipts,
            "pending inputs exceed receipt capacity"
        );
        Ok(())
    }

    pub fn validate_viewport(&self, columns: u16, rows: u16) -> Result<()> {
        ensure!(
            (1..=self.max_columns).contains(&columns) && (1..=self.max_rows).contains(&rows),
            "viewport exceeds configured limits"
        );
        Ok(())
    }
}

/// Serialize without allocating an oversized wire message.
pub fn serialize(value: &impl Serialize, max_bytes: usize) -> Result<String> {
    struct Bounded {
        bytes: Vec<u8>,
        maximum: usize,
    }
    impl std::io::Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let length = self
                .bytes
                .len()
                .checked_add(bytes.len())
                .filter(|length| *length <= self.maximum)
                .ok_or_else(|| std::io::Error::other("frame byte limit exceeded"))?;
            if length > self.bytes.capacity() {
                let capacity = length
                    .max(self.bytes.capacity().saturating_mul(2))
                    .min(self.maximum);
                self.bytes
                    .try_reserve_exact(capacity - self.bytes.len())
                    .map_err(std::io::Error::other)?;
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Bounded {
        bytes: Vec::new(),
        maximum: max_bytes,
    };
    serde_json::to_writer(&mut writer, value)?;
    Ok(String::from_utf8(writer.bytes)?)
}

/// Measure wire bytes without allocating a second candidate frame.
pub fn serialized_size(value: &impl Serialize, max_bytes: usize) -> Result<usize> {
    struct Counter {
        length: usize,
        maximum: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.length = self
                .length
                .checked_add(bytes.len())
                .filter(|length| *length <= self.maximum)
                .ok_or_else(|| std::io::Error::other("frame byte limit exceeded"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter {
        length: 0,
        maximum: max_bytes,
    };
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.length)
}
