mod export;
mod import;
mod utf8;

use super::Size;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AsciicastVersion {
    #[default]
    V2,
    V3,
}

#[derive(Clone, Debug, Default)]
pub struct AsciicastExportOptions {
    pub version: AsciicastVersion,
    /// Disclose explicitly recorded input in the exported file. Disabled by default.
    pub include_input: bool,
    /// Include complete initial native state, including hidden history and images.
    /// Enable only when that information may be disclosed to the file's recipients.
    pub include_native_snapshot: bool,
}

#[derive(Clone, Debug)]
pub struct AsciicastImportOptions {
    /// Retain input events as metadata. They never enter the playback terminal.
    pub record_input: bool,
    pub checkpoint_interval: Duration,
    /// Decode the native extension only when the file comes from a trusted source.
    /// Standard imports ignore it completely and use the portable ANSI bootstrap.
    /// This does not grant image file, temporary-file or shared-memory host access.
    pub trust_native_snapshot: bool,
}

impl Default for AsciicastImportOptions {
    fn default() -> Self {
        Self {
            record_input: false,
            checkpoint_interval: Duration::from_secs(5),
            trust_native_snapshot: false,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct NativeExtension {
    snapshot: String,
    size: Size,
    bootstrap_events: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial_viewport_row: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation: Option<crate::CheckpointContinuation>,
}
