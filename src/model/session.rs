use super::Theme;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// Terminal rows to read without changing the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReadScope {
    Viewport,
    Screen,
    History,
}

impl std::str::FromStr for ReadScope {
    type Err = crate::Error;

    fn from_str(value: &str) -> crate::Result<Self> {
        match value {
            "viewport" => Ok(Self::Viewport),
            "screen" => Ok(Self::Screen),
            "history" => Ok(Self::History),
            _ => Err(crate::Error::invalid(
                "scope must be viewport, screen, or history",
            )),
        }
    }
}

/// Encoding for terminal text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReadFormat {
    Plain,
    Vt,
    Html,
}

impl std::str::FromStr for ReadFormat {
    type Err = crate::Error;

    fn from_str(value: &str) -> crate::Result<Self> {
        match value {
            "plain" => Ok(Self::Plain),
            "vt" => Ok(Self::Vt),
            "html" => Ok(Self::Html),
            _ => Err(crate::Error::invalid("format must be plain, vt, or html")),
        }
    }
}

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

/// Default decoded byte budget for one OSC 5522 clipboard write transaction.
pub const DEFAULT_CLIPBOARD_WRITE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Application clipboard grants, independent of explicit user copy and paste.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct ClipboardPolicy {
    pub read: bool,
    pub write: bool,
    /// Bounds decoded OSC 5522 writes, not OSC 52 or provider read results.
    pub write_max_bytes: usize,
}

impl Default for ClipboardPolicy {
    fn default() -> Self {
        Self {
            read: false,
            write: false,
            write_max_bytes: DEFAULT_CLIPBOARD_WRITE_MAX_BYTES,
        }
    }
}

/// Independent host grants and parser resource policy.
/// Full semantic capture requires the host's explicit capture consent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct TerminalPolicy {
    pub semantic_capture: SemanticCapture,
    pub reply_policy: ReplyPolicy,
    /// Allow CSI 21 t title replies. Titles can contain child-controlled input.
    pub title_report_enabled: bool,
    pub clipboard: ClipboardPolicy,
    pub images: ImagePolicy,
}

impl Default for TerminalPolicy {
    fn default() -> Self {
        Self {
            semantic_capture: SemanticCapture::default(),
            reply_policy: ReplyPolicy::default(),
            title_report_enabled: true,
            clipboard: ClipboardPolicy::default(),
            images: ImagePolicy::default(),
        }
    }
}

/// Application grants for Kitty images. Host resources are denied by default.
///
/// Apply this builder with [`SessionOptions::with_image_policy`]. The session
/// stores only the existing image options, not a second policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct ImagePolicy {
    pub storage_limit: Option<u64>,
    pub file_access: bool,
    pub temp_file_access: bool,
    pub shared_memory_access: bool,
}

impl ImagePolicy {
    /// Limit decoded image bytes per screen. Zero disables the protocol.
    #[must_use]
    pub fn with_storage_limit(mut self, bytes_per_screen: u64) -> Self {
        self.storage_limit = Some(bytes_per_screen);
        self
    }

    /// Permit image reads from host files under the engine's account.
    #[must_use]
    pub fn with_file_access(mut self, allowed: bool) -> Self {
        self.file_access = allowed;
        self
    }

    /// Permit image reads and deletion of validated temporary image files.
    #[must_use]
    pub fn with_temp_file_access(mut self, allowed: bool) -> Self {
        self.temp_file_access = allowed;
        self
    }

    /// Permit image reads and unlinking of named host shared-memory objects.
    #[must_use]
    pub fn with_shared_memory_access(mut self, allowed: bool) -> Self {
        self.shared_memory_access = allowed;
        self
    }
}

/// Effective local Kitty graphics capabilities for the active screen.
///
/// Access fields include the native grant, protocol enablement and platform
/// support. They do not grant access or describe a remote peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct GraphicsCapabilities {
    /// The native storage limit is nonzero, so Kitty commands are enabled.
    pub enabled: bool,
    /// Effective decoded image budget in bytes per screen.
    pub image_storage_limit: u64,
    /// Images can arrive directly in terminal output.
    pub direct: bool,
    /// The session can load host image files.
    pub file_access: bool,
    /// The session can load and delete validated temporary image files.
    pub temp_file_access: bool,
    /// The session can load and unlink named host shared-memory objects.
    pub shared_memory_access: bool,
    /// This target supports the native POSIX shared-memory medium.
    /// This does not imply that the session grants access.
    pub shared_memory_supported: bool,
}

/// Session settings. Start with [`Self::default`] or [`Self::bounded`], then use
/// fluent methods or change public fields. Session creation validates geometry.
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
    /// Allow child title queries. This preserves the engine's existing default.
    #[serde(default = "enabled")]
    pub title_report_enabled: bool,
    /// Maximum decoded bytes in one OSC 5522 clipboard write transaction.
    /// Zero permits no data; usize::MAX removes the byte bound, not permission checks.
    #[serde(default = "default_clipboard_write_max_bytes")]
    pub clipboard_write_max_bytes: usize,
    #[serde(default)]
    pub intelligence_retention: crate::IntelligenceRetention,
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

impl SessionOptions {
    /// Apply parser policy without changing geometry or retention.
    #[must_use]
    pub fn with_terminal_policy(mut self, policy: TerminalPolicy) -> Self {
        self.semantic_capture = policy.semantic_capture;
        self.reply_policy = policy.reply_policy;
        self.title_report_enabled = policy.title_report_enabled;
        self.clipboard_read = policy.clipboard.read;
        self.clipboard_write = policy.clipboard.write;
        self.clipboard_write_max_bytes = policy.clipboard.write_max_bytes;
        self.with_image_policy(policy.images)
    }

    /// Configured policy. A session report includes native limits and grants.
    pub fn terminal_policy(&self) -> TerminalPolicy {
        TerminalPolicy {
            semantic_capture: self.semantic_capture,
            reply_policy: self.reply_policy,
            title_report_enabled: self.title_report_enabled,
            clipboard: ClipboardPolicy {
                read: self.clipboard_read,
                write: self.clipboard_write,
                write_max_bytes: self.clipboard_write_max_bytes,
            },
            images: ImagePolicy {
                storage_limit: Some(self.image_storage_limit),
                file_access: self.image_file_access,
                temp_file_access: self.image_temp_file_access,
                shared_memory_access: self.image_shared_memory_access,
            },
        }
    }

    /// Start with finite retention limits and otherwise unchanged defaults.
    ///
    /// Scrollback uses an 8 MiB byte budget and approximately 10,000 lines.
    /// Decoded Kitty images use at most 16 MiB per screen (32 MiB across both).
    /// The event journal retains the newest 1,024 events in memory, not on disk.
    ///
    /// Native scrollback pruning uses whole pages. Event payload sizes vary.
    /// These limits do not cap total process memory or the owned PTY queue.
    /// A scheduler can further restrict native resource limits.
    pub fn bounded() -> Self {
        Self::default()
            .with_scrollback_bytes(8 * 1024 * 1024)
            .with_scrollback_lines(10_000)
            .with_image_storage_limit(16 * 1024 * 1024)
            .with_event_retention(1024)
    }

    /// Set grid dimensions. Session creation validates native and PTY bounds.
    #[must_use]
    pub fn with_size(mut self, columns: u32, rows: u32) -> Self {
        self.columns = columns;
        self.rows = rows;
        self
    }

    /// Set cell dimensions in pixels. Session creation validates pixel bounds.
    #[must_use]
    pub fn with_cell_size(mut self, width: u32, height: u32) -> Self {
        self.cell_width = width;
        self.cell_height = height;
        self
    }

    /// Select the interactive shell. `spawn_command` uses its supplied command.
    #[must_use]
    pub fn with_shell(mut self, shell: impl Into<String>) -> Self {
        self.shell = Some(shell.into());
        self
    }

    /// Set the working directory. A supplied command's directory takes precedence.
    #[must_use]
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Limit scrollback lines at native page granularity. Zero disables history.
    #[must_use]
    pub fn with_scrollback_lines(mut self, lines: usize) -> Self {
        self.scrollback_max_lines = Some(lines);
        self
    }

    /// Set the native scrollback byte budget. Zero disables history.
    #[must_use]
    pub fn with_scrollback_bytes(mut self, bytes: usize) -> Self {
        self.scrollback_max_bytes = Some(bytes);
        self
    }

    /// Limit decoded Kitty image bytes per screen. Zero disables images.
    #[must_use]
    pub fn with_image_storage_limit(mut self, bytes_per_screen: u64) -> Self {
        self.image_storage_limit = bytes_per_screen;
        self
    }

    /// Replace grants. Keep the current budget unless the policy specifies one.
    #[must_use]
    pub fn with_image_policy(mut self, policy: ImagePolicy) -> Self {
        if let Some(limit) = policy.storage_limit {
            self.image_storage_limit = limit;
        }
        self.image_file_access = policy.file_access;
        self.image_temp_file_access = policy.temp_file_access;
        self.image_shared_memory_access = policy.shared_memory_access;
        self
    }

    /// Retain the newest events in memory. Zero disables journal retention.
    /// This does not disable intelligence or impose an event-payload byte limit.
    #[must_use]
    pub fn with_event_retention(mut self, events: usize) -> Self {
        self.event_retention = Some(events);
        self
    }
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
            title_report_enabled: true,
            clipboard_write_max_bytes: DEFAULT_CLIPBOARD_WRITE_MAX_BYTES,
            intelligence_retention: crate::IntelligenceRetention::default(),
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

fn default_clipboard_write_max_bytes() -> usize {
    DEFAULT_CLIPBOARD_WRITE_MAX_BYTES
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
    fn terminal_policy_round_trip_keeps_grants_separate_from_limits() {
        use super::*;
        let policy: TerminalPolicy = serde_json::from_value(serde_json::json!({
            "semantic_capture": "disabled",
            "reply_policy": "host_managed",
            "title_report_enabled": false,
            "clipboard": {"write_max_bytes": 0},
            "images": {"storage_limit": 8192}
        }))
        .unwrap();
        let options = SessionOptions::default().with_terminal_policy(policy);
        let reported = options.terminal_policy();
        assert_eq!(reported, policy);
        assert!(!reported.clipboard.read);
        assert!(!reported.clipboard.write);
        assert!(!reported.images.file_access);
        assert!(!reported.images.temp_file_access);
        assert!(!reported.images.shared_memory_access);
        assert_eq!(
            serde_json::from_value::<TerminalPolicy>(serde_json::to_value(reported).unwrap())
                .unwrap(),
            reported
        );
        assert!(
            serde_json::from_value::<TerminalPolicy>(serde_json::json!({
                "clipboard": {"wrtie": true}
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<TerminalPolicy>(serde_json::json!({
                "images": {"file_acess": true}
            }))
            .is_err()
        );
    }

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
