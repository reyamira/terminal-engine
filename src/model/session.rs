use super::Theme;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

pub(crate) fn dimensions(columns: u32, rows: u32) -> crate::Result<(u16, u16)> {
    let columns = u16::try_from(columns)
        .ok()
        .filter(|value| *value != 0)
        .ok_or_else(|| crate::Error::invalid("columns must be from 1 through 65535"))?;
    let rows = u16::try_from(rows)
        .ok()
        .filter(|value| *value != 0)
        .ok_or_else(|| crate::Error::invalid("rows must be from 1 through 65535"))?;
    Ok((columns, rows))
}

/// Validate native grid coordinates and the PTY's positive u16 pixel dimensions.
pub fn validate_size(
    columns: u32,
    rows: u32,
    cell_width: u32,
    cell_height: u32,
) -> crate::Result<()> {
    dimensions(columns, rows)?;
    for (cells, metric) in [(columns, cell_width), (rows, cell_height)] {
        if metric == 0
            || cells
                .checked_mul(metric)
                .is_none_or(|pixels| pixels > u32::from(u16::MAX))
        {
            return Err(crate::Error::invalid(
                "cell metrics must be positive and total pixel dimensions at most 65535",
            ));
        }
    }
    Ok(())
}

/// Fresh identity for this incarnation, unrelated to a PID, title, or OSC claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct SessionId(
    #[cfg_attr(feature = "schema", schemars(with = "String"))] pub(crate) uuid::Uuid,
);

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// No configured Kitty image budget. Native storage uses the platform's
/// largest `usize` limit and still allocates only as images arrive.
pub const DEFAULT_IMAGE_STORAGE_LIMIT: u64 = u64::MAX;

fn default_image_storage_limit() -> u64 {
    DEFAULT_IMAGE_STORAGE_LIMIT
}

/// Identity advertised to child processes and native terminal queries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct TerminalIdentity {
    pub term_program: String,
    pub term_program_version: String,
    pub enquiry: String,
    pub xtversion: String,
}

impl Default for TerminalIdentity {
    fn default() -> Self {
        Self {
            term_program: "terminal-engine".into(),
            term_program_version: env!("CARGO_PKG_VERSION").into(),
            enquiry: "terminal-engine".into(),
            xtversion: concat!("terminal-engine ", env!("CARGO_PKG_VERSION")).into(),
        }
    }
}

/// Shell marker retention. Command and error text require explicit opt-in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SemanticCapture {
    /// Ignore shell markers in engine events and terminal intelligence.
    Disabled,
    #[default]
    /// Retain shell phases, exit codes, and payload-presence flags only.
    Metadata,
    /// Also retain command and error payloads as lossless JSON byte arrays.
    Full,
}

/// Exactly one party owns terminal replies; explicit user input is independent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReplyPolicy {
    #[default]
    Native,
    HostManaged,
    Disabled,
}

/// Session settings. Start with [`Self::default`] and change the required fields.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct SessionOptions {
    pub shell: Option<String>,
    pub cwd: Option<PathBuf>,
    #[serde(default = "enabled")]
    pub shell_integration: bool,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default)]
    pub identity: TerminalIdentity,
    #[serde(default)]
    pub semantic_capture: SemanticCapture,
    #[serde(default)]
    pub reply_policy: ReplyPolicy,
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

#[cfg(feature = "recording")]
impl SessionOptions {
    /// Replay cannot inherit live-session grants to host image resources.
    pub(crate) fn restrict_replay_host_resources(&mut self) {
        self.image_file_access = false;
        self.image_temp_file_access = false;
        self.image_shared_memory_access = false;
    }
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            shell: None,
            cwd: None,
            shell_integration: true,
            theme: Theme::default(),
            identity: TerminalIdentity::default(),
            semantic_capture: SemanticCapture::default(),
            reply_policy: ReplyPolicy::default(),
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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

#[cfg(test)]
mod tests {
    use super::validate_size;

    #[test]
    fn size_validation_preserves_native_and_transport_bounds() {
        validate_size(65535, 1, 1, 65535).unwrap();
        validate_size(1, 65535, 65535, 1).unwrap();
        for (columns, rows, cell_width, cell_height) in [
            (0, 1, 1, 1),
            (1, 0, 1, 1),
            (65536, 1, 1, 1),
            (1, 65536, 1, 1),
            (1, 1, 0, 1),
            (1, 1, 1, 0),
            (2, 1, 32768, 1),
            (1, 2, 1, 32768),
            (65535, 1, u32::MAX, 1),
            (1, 65535, 1, u32::MAX),
        ] {
            assert_eq!(
                validate_size(columns, rows, cell_width, cell_height)
                    .unwrap_err()
                    .kind(),
                crate::ErrorKind::InvalidInput,
                "geometry: {columns}x{rows}, cell: {cell_width}x{cell_height}",
            );
        }
    }
}
