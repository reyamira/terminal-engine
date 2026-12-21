pub use libghostty_vt::key::Key as PhysicalKey;
use serde::{Deserialize, Serialize};

/// Application-negotiated input state, independent of host encoder overrides.
/// Mouse flags are individual DEC modes, not an inferred encoder precedence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InputModes {
    pub cursor_keys: bool,
    pub keypad_keys: bool,
    pub backarrow_key: bool,
    pub numlock_keypad: bool,
    pub alt_esc_prefix: bool,
    pub alt_sends_esc: bool,
    pub x10_mouse: bool,
    pub normal_mouse: bool,
    pub button_mouse: bool,
    pub any_mouse: bool,
    /// Whether Ghostty currently has any mouse tracking mode enabled.
    pub mouse_tracking: bool,
    pub utf8_mouse: bool,
    pub sgr_mouse: bool,
    pub urxvt_mouse: bool,
    pub sgr_pixels_mouse: bool,
    pub focus_events: bool,
    pub bracketed_paste: bool,
    /// The negotiated mode, even on the primary screen.
    pub alternate_scroll: bool,
    /// The active screen, not the value of an individual screen-switch mode.
    pub alternate_screen: bool,
    pub kitty_keyboard: KittyKeyboardFlags,
    pub cursor: InputCursor,
}

/// Cursor metadata in the active terminal area, independent of viewport scrolling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InputCursor {
    /// Zero-based active-area column.
    pub column: u16,
    /// Zero-based active-area row.
    pub row: u16,
    /// Application visibility, before viewport clipping or host focus policy.
    pub visible: bool,
    pub blinking: bool,
    pub pending_wrap: bool,
    /// False when semantic prompt metadata is absent or the alternate screen is active.
    pub at_prompt: bool,
}

/// Kitty keyboard protocol flags. Unknown bits remain available through [`Self::bits`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct KittyKeyboardFlags(u8);

impl KittyKeyboardFlags {
    pub const DISABLED: Self = Self(0);
    pub const DISAMBIGUATE: Self = Self(1);
    pub const REPORT_EVENTS: Self = Self(2);
    pub const REPORT_ALTERNATES: Self = Self(4);
    pub const REPORT_ALL: Self = Self(8);
    pub const REPORT_ASSOCIATED: Self = Self(16);
    pub const ALL: Self = Self(31);

    pub const fn from_bits_retain(bits: u8) -> Self {
        Self(bits)
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn contains(self, flags: Self) -> bool {
        self.0 & flags.0 == flags.0
    }
}

/// Host encoder options, applied after the application's negotiated modes.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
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
#[non_exhaustive]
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
#[derive(Clone, Debug, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Serialize, Deserialize)]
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

/// What `Session::select_retained` selects between or at its positions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionUnit {
    Cells,
    Rectangle,
    Word,
    Line,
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
