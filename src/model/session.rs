use super::Theme;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// Fresh identity for this incarnation, unrelated to a PID, title, or OSC claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub(crate) uuid::Uuid);

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    Owned,
    Attached,
    Replay,
}

/// No configured Kitty image budget. Native storage uses the platform's
/// largest `usize` limit and still allocates only as images arrive.
pub const DEFAULT_IMAGE_STORAGE_LIMIT: u64 = u64::MAX;

fn default_image_storage_limit() -> u64 {
    DEFAULT_IMAGE_STORAGE_LIMIT
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionOptions {
    pub shell: Option<String>,
    pub cwd: Option<PathBuf>,
    #[serde(default = "enabled")]
    pub shell_integration: bool,
    #[serde(default)]
    pub theme: Theme,
    pub columns: u32,
    pub rows: u32,
    pub cell_width: u32,
    pub cell_height: u32,
    /// Decoded Kitty image bytes per primary or alternate screen.
    /// The default has no configured budget; native address-space limits apply.
    /// Zero disables images. Storage grows on demand, not at session creation.
    #[serde(default = "default_image_storage_limit")]
    pub image_storage_limit: u64,
    /// Optional scrollback limits. None means unlimited; allocation grows on demand.
    #[serde(default)]
    pub scrollback_max_bytes: Option<usize>,
    #[serde(default)]
    pub scrollback_max_lines: Option<usize>,
    /// Retain all events on disk by default. Some limits retained event count.
    #[serde(default)]
    pub event_retention: Option<usize>,
    /// Application OSC clipboard reads only; explicit user paste is independent.
    #[serde(default)]
    pub clipboard_read: bool,
    /// Application OSC clipboard writes only; explicit user copy is independent.
    #[serde(default)]
    pub clipboard_write: bool,
    #[serde(default)]
    pub image_file_access: bool,
    #[serde(default)]
    pub image_temp_file_access: bool,
    #[serde(default)]
    pub image_shared_memory_access: bool,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            shell: None,
            cwd: None,
            shell_integration: true,
            theme: Theme::default(),
            columns: 80,
            rows: 24,
            cell_width: 10,
            cell_height: 20,
            image_storage_limit: DEFAULT_IMAGE_STORAGE_LIMIT,
            scrollback_max_bytes: None,
            scrollback_max_lines: None,
            event_retention: None,
            clipboard_read: false,
            clipboard_write: false,
            image_file_access: false,
            image_temp_file_access: false,
            image_shared_memory_access: false,
        }
    }
}

fn enabled() -> bool {
    true
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub kind: &'static str,
    pub pid: Option<u32>,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub columns: u32,
    pub rows: u32,
    pub cell_width: u32,
    pub cell_height: u32,
    pub revision: u64,
    pub title: String,
    pub cwd: Option<String>,
    pub scrollback_rows: u32,
    pub viewport_offset: u32,
    pub alternate_screen: bool,
    pub synchronized_output: bool,
    pub mouse_shape: &'static str,
    /// Host composition overlay, never terminal contents or PTY input.
    pub preedit: String,
    pub image_count: usize,
    pub placement_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionEvent {
    pub sequence: u64,
    pub kind: std::borrow::Cow<'static, str>,
    pub data: Value,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EventBatch {
    pub events: Vec<SessionEvent>,
    /// Last published sequence. Pass this unchanged as the next exclusive `after` cursor.
    pub next_sequence: u64,
    pub oldest_sequence: u64,
    pub gap: bool,
}
