pub use libghostty_vt::key::Key as PhysicalKey;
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

pub use libghostty_vt::effect::{
    ClipboardContent, ClipboardLocation, ClipboardReadError, ClipboardWriteError,
};

/// OS clipboard access runs synchronously on the session owner thread.
/// Implementations must return the actual operation result before returning.
pub trait ClipboardProvider {
    fn read(
        &mut self,
        location: ClipboardLocation,
        mimes: &[&[u8]],
        list: bool,
    ) -> std::result::Result<ClipboardReadData, ClipboardReadError>;
    fn write(
        &mut self,
        location: ClipboardLocation,
        contents: &[ClipboardContent<'_>],
    ) -> std::result::Result<(), ClipboardWriteError>;
}

pub struct ClipboardRepresentation {
    pub mime: Vec<u8>,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct ClipboardReadData {
    pub contents: Vec<ClipboardRepresentation>,
    pub available_mimes: Vec<Vec<u8>>,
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

/// Host defaults only. Application OSC overrides remain a separate native layer.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Theme {
    #[serde(deserialize_with = "Option::<u32>::deserialize")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub foreground: Option<u32>,
    #[serde(deserialize_with = "Option::<u32>::deserialize")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub background: Option<u32>,
    #[serde(deserialize_with = "Option::<u32>::deserialize")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub cursor: Option<u32>,
    pub palette: Vec<u32>,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            foreground: Some(0xffffff),
            background: Some(0x282c34),
            cursor: None,
            palette: libghostty_vt::color::Palette::default()
                .0
                .into_iter()
                .map(crate::vt::rgb)
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ThemeReport {
    pub defaults: Theme,
    pub effective: Theme,
    pub color_scheme: Option<&'static str>,
}

/// Host encoder options, applied after the application's negotiated modes.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct KeyboardOptions {
    #[serde(default)]
    pub macos_option_as_alt: MacosOptionAsAlt,
    /// None follows native terminal state; Some overrides backarrow encoding.
    pub backarrow_key_mode: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MacosOptionAsAlt {
    #[default]
    False,
    True,
    Left,
    Right,
}

/// Host selection policy. Native cell-relative drag thresholds remain unchanged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct GestureOptions {
    /// Native nanosecond storage supports at most u64::MAX / 1_000_000 milliseconds.
    pub multi_click_interval_ms: u64,
    /// None follows the current cell width. Some specifies physical pixels.
    pub multi_click_distance_px: Option<f64>,
    /// None uses native word boundaries; Some replaces them, including an empty list.
    pub word_boundary_codepoints: Option<Vec<char>>,
    pub single_click: SelectionBehavior,
    pub double_click: SelectionBehavior,
    pub triple_click: SelectionBehavior,
}

impl Default for GestureOptions {
    fn default() -> Self {
        Self {
            multi_click_interval_ms: 500,
            multi_click_distance_px: None,
            word_boundary_codepoints: None,
            single_click: SelectionBehavior::Cell,
            double_click: SelectionBehavior::Word,
            triple_click: SelectionBehavior::Line,
        }
    }
}

impl GestureOptions {
    pub fn validate(&self) -> crate::Result<()> {
        if self.multi_click_interval_ms > u64::MAX / 1_000_000 {
            return Err("multi-click interval exceeds native u64 nanoseconds".into());
        }
        if self
            .multi_click_distance_px
            .is_some_and(|distance| !distance.is_finite() || distance < 0.0)
        {
            return Err("multi-click distance must be finite and nonnegative".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SelectionBehavior {
    Cell,
    Word,
    Line,
    Output,
}

impl From<SelectionBehavior> for libghostty_vt::selection::gesture::Behavior {
    fn from(value: SelectionBehavior) -> Self {
        match value {
            SelectionBehavior::Cell => Self::Cell,
            SelectionBehavior::Word => Self::Word,
            SelectionBehavior::Line => Self::Line,
            SelectionBehavior::Output => Self::Output,
        }
    }
}

/// Defaults restored by application DECSCUSR 0, not a forced cursor override.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CursorDefaults {
    pub style: Option<CursorDefaultStyle>,
    pub blink: Option<bool>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CursorDefaultStyle {
    Block,
    Bar,
    Underline,
    Hollow,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameOptions {
    pub overscan_above: u16,
    pub overscan_below: u16,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScrollNavigation {
    Top,
    Bottom,
    Row { row: u64 },
    Delta { delta: i64 },
    Prompt { delta: i64 },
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

#[derive(Debug, Default, Serialize)]
pub struct Frame {
    pub columns: u32,
    pub rows: u32,
    pub revision: u64,
    pub background: u32,
    pub cursor: Cursor,
    pub synchronized_output: bool,
    pub mouse_shape: &'static str,
    pub preedit: String,
    pub lines: Vec<FrameRow>,
    pub overscan_lines: Vec<FrameRow>,
    pub overscan_above: u16,
    pub overscan_below: u16,
    pub placements: Vec<ImagePlacement>,
    pub image_screen: u64,
    pub image_storage_generation: u64,
    pub image_placements_generation: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct Cursor {
    pub column: u32,
    pub row: u32,
    pub visible: bool,
    pub style: &'static str,
    pub blink: bool,
    pub color: Option<u32>,
    pub password_input: bool,
    pub wide_tail: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct FrameRow {
    /// Viewport index, absent for overscan rows.
    pub index: Option<u32>,
    pub viewport_y: i32,
    /// Native opaque identity, serialized losslessly as its two-word debug string.
    #[serde(serialize_with = "serialize_row_id")]
    pub id: Option<libghostty_vt::render::RowId>,
    pub revision: u64,
    pub wrapped: bool,
    pub cells: Vec<FrameCell>,
}

fn serialize_row_id<S: serde::Serializer>(
    id: &Option<libghostty_vt::render::RowId>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    match id {
        Some(id) => serializer.collect_str(&format_args!("{id:?}")),
        None => serializer.serialize_none(),
    }
}

/// Colors are final display RGB values, with inverse, faint, and invisible applied.
/// Style flags preserve protocol state. Consumers must not apply those effects again.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct FrameCell {
    pub text: String,
    pub width: u8,
    pub fg: u32,
    pub bg: u32,
    pub bold: bool,
    pub italic: bool,
    pub underline: &'static str,
    pub underline_color: Option<u32>,
    pub strikethrough: bool,
    pub overline: bool,
    pub blink: bool,
    pub inverse: bool,
    pub faint: bool,
    pub invisible: bool,
    pub selected: bool,
    pub image_placeholder: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImagePlacement {
    pub generation: u64,
    pub image_id: u32,
    pub placement_id: u32,
    pub layer: &'static str,
    pub z: i32,
    pub column: i32,
    pub row: i32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub width: u32,
    pub height: u32,
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
}

#[derive(Debug, Serialize)]
pub struct ImageResource<'a> {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub format: &'static str,
    pub pixels: &'a [u8],
    pub generation: u64,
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

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum KeyAction {
    Press,
    Repeat,
    Release,
}

/// Physical keyboard event and committed text. Preedit uses Session::set_preedit.
/// Frontends must remove platform placeholders from physical events before calling.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct KeyInput {
    pub action: KeyAction,
    #[serde(
        serialize_with = "serialize_physical_key",
        deserialize_with = "deserialize_physical_key"
    )]
    #[cfg_attr(feature = "schema", schemars(schema_with = "physical_key_schema"))]
    pub physical_key: PhysicalKey,
    #[serde(default)]
    pub modifiers: u32,
    #[serde(default)]
    pub consumed_modifiers: u32,
    #[serde(default)]
    pub unshifted_codepoint: Option<char>,
    /// Committed Unicode text, not physical control-key text or platform key placeholders.
    #[serde(default)]
    pub text: String,
    /// Native composing metadata; text must not contain the preedit overlay.
    #[serde(default)]
    pub composing: bool,
}

/// C0 and DEL belong to physical keys or raw input, not committed key text.
/// Private-use Unicode is valid text, including platform function-key codepoint ranges.
pub fn is_valid_key_text(text: &str) -> bool {
    !text
        .chars()
        .any(|character| character <= '\u{1f}' || character == '\u{7f}')
}

fn serialize_physical_key<S: serde::Serializer>(
    key: &PhysicalKey,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_i32((*key).into())
}

fn deserialize_physical_key<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<PhysicalKey, D::Error> {
    PhysicalKey::try_from(i32::deserialize(deserializer)?).map_err(|_| {
        serde::de::Error::custom("physical_key must be a pinned Ghostty Key discriminant")
    })
}

#[cfg(feature = "schema")]
fn physical_key_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let values: Vec<i32> = (0..=i32::from(PhysicalKey::Paste))
        .filter(|value| PhysicalKey::try_from(*value).is_ok())
        .collect();
    schemars::json_schema!({ "type": "integer", "enum": values })
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MouseInput {
    pub action: String,
    pub button: String,
    pub column: u32,
    pub row: u32,
    /// Physical pointer position within the cell, in the half-open range [0, 1).
    #[serde(default = "cell_center")]
    pub column_fraction: f64,
    #[serde(default = "cell_center")]
    pub row_fraction: f64,
    #[serde(default)]
    pub modifiers: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SelectionInput {
    pub kind: String,
    #[serde(default)]
    pub column: u32,
    #[serde(default)]
    pub row: u32,
    pub end_column: Option<u32>,
    pub end_row: Option<u32>,
    #[serde(default)]
    pub rectangle: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GestureInput {
    pub action: String,
    #[serde(default)]
    pub column: i32,
    #[serde(default)]
    pub row: i32,
    /// Exact pointer positions within each cell, from 0.0 through 1.0.
    /// Omitted fractions use cell centers. Native selection thresholds remain unchanged.
    #[serde(default = "cell_center")]
    pub column_fraction: f64,
    #[serde(default = "cell_center")]
    pub row_fraction: f64,
    #[serde(default = "one_click")]
    pub click_count: u8,
    #[serde(default)]
    pub modifiers: u32,
}

fn one_click() -> u8 {
    1
}
fn cell_center() -> f64 {
    0.5
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SearchMatch {
    pub start: CellPosition,
    pub end: CellPosition,
    pub index: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CellPosition {
    pub column: u32,
    pub row: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SearchResult {
    pub query: String,
    pub total_matches: usize,
    pub matches: Vec<SearchMatch>,
    pub selected: Option<SearchMatch>,
}
