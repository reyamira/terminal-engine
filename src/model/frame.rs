use serde::Serialize;

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameOptions {
    pub overscan_above: u16,
    pub overscan_below: u16,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Frame {
    pub columns: u32,
    pub rows: u32,
    pub revision: u64,
    /// Current terminal default foreground, before cell styling.
    pub foreground: u32,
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

#[derive(Clone, Debug, Default, Serialize)]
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

#[derive(Clone, Debug, Default, Serialize)]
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FrameCell {
    pub text: String,
    pub width: u8,
    pub fg: u32,
    pub bg: u32,
    /// Post-inverse foreground before faint and invisible display conversion.
    /// Renderers use this value with foreground alpha. Other consumers can
    /// continue to use the final display RGB in `fg`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_faint_foreground: Option<u32>,
    /// True when SGR supplies a background, including one equal to the default.
    pub background_explicit: bool,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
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
