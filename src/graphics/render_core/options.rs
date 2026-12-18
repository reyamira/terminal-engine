use crate::{Error, ErrorKind, Result};
use std::path::PathBuf;

/// Where contextual shaping may join adjacent terminal cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShapingBoundary {
    /// Join cells with the same terminal style.
    #[default]
    Run,
    /// Shape each cell separately, keeping its combining characters together.
    Cell,
}

/// Preferred rendering of emoji, subject to the supplied fonts' capabilities.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmojiPresentation {
    #[default]
    Auto,
    Text,
    Emoji,
}

/// Portable font selection, shaping, and raster controls.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Typography {
    /// OpenType tags and values, such as `(*b"calt", 0)` or `(*b"ss01", 1)`.
    pub features: Vec<([u8; 4], u32)>,
    /// Disable optional ligatures and contextual alternates, not required script shaping.
    pub ligatures: bool,
    pub shaping_boundary: ShapingBoundary,
    /// Families tried in order when the selected face lacks a cell's characters.
    pub fallback_families: Vec<String>,
    /// Permit other loaded fonts after the configured families.
    pub system_fallback: bool,
    /// Requested weight. Static faces below 600 synthesize requests of 600 or more.
    pub normal_weight: u16,
    /// Requested bold weight; terminal cell advances do not change.
    pub bold_weight: u16,
    pub bold_family: Option<String>,
    pub italic_family: Option<String>,
    pub bold_italic_family: Option<String>,
    /// Additional monochrome outline thickening in pixels; color glyphs stay unchanged.
    pub thickening: f32,
    /// Explicit VS15/VS16 selectors override this preference when a suitable face exists.
    pub emoji_presentation: EmojiPresentation,
    /// Horizontal ink offset in pixels; cell positions and widths stay unchanged.
    pub offset_x: f32,
}

impl Default for Typography {
    fn default() -> Self {
        Self {
            features: Vec::new(),
            ligatures: true,
            shaping_boundary: ShapingBoundary::Run,
            fallback_families: Vec::new(),
            system_fallback: true,
            normal_weight: 400,
            bold_weight: 700,
            bold_family: None,
            italic_family: None,
            bold_italic_family: None,
            thickening: 0.0,
            emoji_presentation: EmojiPresentation::Auto,
            offset_x: 0.0,
        }
    }
}

/// Font, cell geometry, appearance, and allocation limits shared by renderers.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RenderOptions {
    pub font_family: String,
    /// Font size in output pixels, not points.
    pub font_size: f32,
    pub cell_width: u32,
    pub cell_height: u32,
    /// Text baseline measured down from the cell's top edge.
    pub baseline: f32,
    pub padding: u32,
    pub load_system_fonts: bool,
    pub font_files: Vec<PathBuf>,
    /// Cell spacing uses `cell_width` and `cell_height`; vertical ink uses `baseline`.
    pub typography: Typography,
    pub appearance: super::Appearance,
    pub background_image: Option<super::BackgroundImage>,
    pub cursor_color: super::CellColor,
    pub cursor_text_color: super::CellColor,
    pub selection_background: u32,
    pub selection_foreground: u32,
    pub show_cursor: bool,
    /// Limits both the output bitmap and each decoded image resource.
    pub max_pixels: u64,
    /// Bounds scene construction and image work in bytes.
    ///
    /// The legacy name remains for callers that configured the SVG renderer.
    /// Rendering no longer constructs an SVG document.
    pub max_svg_bytes: usize,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            font_family: "monospace".into(),
            font_size: 16.0,
            cell_width: 10,
            cell_height: 22,
            baseline: 16.0,
            padding: 24,
            load_system_fonts: true,
            font_files: Vec::new(),
            typography: Typography::default(),
            appearance: Default::default(),
            background_image: None,
            cursor_color: super::CellColor::CellForeground,
            cursor_text_color: super::CellColor::CellBackground,
            selection_background: 0x364f73,
            selection_foreground: 0xf4f7ff,
            show_cursor: true,
            max_pixels: 16_777_216,
            max_svg_bytes: 32 * 1024 * 1024,
        }
    }
}

impl RenderOptions {
    pub(crate) fn validate(&self) -> Result<()> {
        self.appearance.validate()?;
        let typography = &self.typography;
        if !(1..=1000).contains(&typography.normal_weight)
            || !(1..=1000).contains(&typography.bold_weight)
            || !typography.thickening.is_finite()
            || !(0.0..=16.0).contains(&typography.thickening)
            || !typography.offset_x.is_finite()
            || typography.offset_x.abs() > self.cell_width as f32
            || typography
                .features
                .iter()
                .any(|(tag, _)| !tag.iter().all(|byte| (b' '..=b'~').contains(byte)))
        {
            return Err(Error::invalid("invalid renderer typography"));
        }
        let mut font_bytes = self.font_family.len();
        for name in typography
            .fallback_families
            .iter()
            .chain(typography.bold_family.iter())
            .chain(typography.italic_family.iter())
            .chain(typography.bold_italic_family.iter())
        {
            if name.trim().is_empty() {
                return Err(Error::invalid("empty renderer font family"));
            }
            font_bytes = font_bytes.checked_add(name.len()).ok_or_else(limit)?;
        }
        self.check_bytes(
            font_bytes,
            typography
                .features
                .len()
                .checked_mul(std::mem::size_of::<([u8; 4], u32)>())
                .ok_or_else(limit)?,
        )?;
        if self.cell_width == 0
            || self.cell_height == 0
            || self.cell_width > 4096
            || self.cell_height > 4096
            || !self.font_size.is_finite()
            || self.font_size <= 0.0
            || self.font_size > 4096.0
            || !self.baseline.is_finite()
            || self.baseline < 0.0
            || self.baseline > self.cell_height as f32
            || self.font_family.trim().is_empty()
            || self.max_pixels == 0
            || self.max_svg_bytes == 0
        {
            return Err(Error::invalid("invalid renderer font, geometry, or limits"));
        }
        self.check_bytes(0, self.font_family.len())
    }

    /// Check padded output geometry before allocating a rendering target.
    pub fn dimensions(&self, columns: u32, rows: u32) -> Result<(u32, u32)> {
        self.validate()?;
        if columns == 0 || rows == 0 {
            return Err(Error::invalid("empty rendering frame"));
        }
        let padding = self.padding.checked_mul(2).ok_or_else(limit)?;
        let width = columns
            .checked_mul(self.cell_width)
            .and_then(|n| n.checked_add(padding))
            .ok_or_else(limit)?;
        let height = rows
            .checked_mul(self.cell_height)
            .and_then(|n| n.checked_add(padding))
            .ok_or_else(limit)?;
        self.check_pixels(width, height)?;
        Ok((width, height))
    }

    pub(crate) fn check_pixels(&self, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(Error::invalid("empty rendering image"));
        }
        let count = u64::from(width) * u64::from(height);
        if count > self.max_pixels || count > (isize::MAX as u64) / 4 {
            return Err(limit());
        }
        Ok(())
    }

    pub(crate) fn check_bytes(&self, current: usize, extra: usize) -> Result<()> {
        if current
            .checked_add(extra)
            .is_none_or(|size| size > self.max_svg_bytes)
        {
            return Err(limit());
        }
        Ok(())
    }
}

pub(super) fn limit() -> Error {
    Error::new(
        ErrorKind::LimitExceeded,
        "rendering exceeds configured limits",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_rejects_overflow_and_pixel_budget_before_allocation() {
        let options = RenderOptions::default();
        assert_eq!(options.dimensions(2, 3).unwrap(), (68, 114));
        assert_eq!(
            options.dimensions(u32::MAX, 1).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
        assert_eq!(
            options.dimensions(0, 1).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        let options = RenderOptions {
            padding: u32::MAX,
            ..options
        };
        assert_eq!(
            options.dimensions(1, 1).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
        let options = RenderOptions {
            max_pixels: 1,
            ..Default::default()
        };
        assert_eq!(
            options.dimensions(1, 1).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
    }
}
