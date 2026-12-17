//! Validated native font and renderer appearance settings.

use super::{GpuError, GpuErrorKind, Result, ffi::NativeAppearance};
use std::ffi::CString;

/// Native font discovery and rasterization settings.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuFontOptions {
    /// Fontconfig family name. Native fallback resolves missing glyphs.
    pub family: String,
    /// Finite positive point size, subject to native font representation.
    pub points: f32,
    /// Positive horizontal physical DPI, represented natively as `u16`.
    pub dpi_x: u32,
    /// Positive vertical physical DPI. The native backend requires uniform DPI.
    pub dpi_y: u32,
}
impl Default for GpuFontOptions {
    fn default() -> Self {
        Self {
            family: "monospace".into(),
            points: 12.0,
            dpi_x: 96,
            dpi_y: 96,
        }
    }
}
impl GpuFontOptions {
    pub(super) fn validate(&self) -> Result<CString> {
        if !self.points.is_finite() || self.points <= 0.0 {
            return Err(GpuError::new(
                GpuErrorKind::InvalidInput,
                "font points must be finite and positive",
            ));
        }
        if self.dpi_x == 0 || self.dpi_y == 0 {
            return Err(GpuError::new(
                GpuErrorKind::InvalidInput,
                "font DPI must be positive",
            ));
        }
        if u16::try_from(self.dpi_x).is_err() || u16::try_from(self.dpi_y).is_err() {
            return Err(GpuError::new(
                GpuErrorKind::LimitExceeded,
                "font DPI exceeds the native u16 representation",
            ));
        }
        if self.dpi_x != self.dpi_y {
            return Err(GpuError::new(
                GpuErrorKind::Unsupported,
                "the native font backend requires equal horizontal and vertical DPI",
            ));
        }
        if self.family.is_empty() {
            return Err(GpuError::new(
                GpuErrorKind::InvalidInput,
                "font family must not be empty",
            ));
        }
        CString::new(self.family.as_str())
            .map_err(|error| GpuError::with_source(GpuErrorKind::InvalidInput, error))
    }
}
/// Renderer style color, resolved against each native terminal cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuColor {
    /// Explicit sRGB color.
    Rgb(u8, u8, u8),
    /// The cell's foreground.
    CellForeground,
    /// The cell's background.
    CellBackground,
}
impl GpuColor {
    fn encode(value: Option<Self>) -> u32 {
        match value {
            None => 0,
            Some(Self::CellForeground) => 1,
            Some(Self::CellBackground) => 2,
            Some(Self::Rgb(r, g, b)) => {
                0x0100_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
            }
        }
    }
}
/// Renderer-only appearance. Terminal theme colors and cursor shape remain authoritative.
/// `None` style colors use the native renderer defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuAppearance {
    /// Background alpha, from zero through one.
    pub background_opacity: f64,
    /// Apply background opacity to explicitly colored cells too.
    pub background_opacity_cells: bool,
    /// Cursor alpha, from zero through one.
    pub cursor_opacity: f64,
    /// Native minimum text contrast ratio, from 1 through 21.
    pub minimum_contrast: f32,
    /// Selection text color.
    pub selection_foreground: Option<GpuColor>,
    /// Selection background color.
    pub selection_background: Option<GpuColor>,
    /// Search match text color.
    pub search_foreground: Option<GpuColor>,
    /// Search match background color.
    pub search_background: Option<GpuColor>,
    /// Selected search match text color.
    pub search_selected_foreground: Option<GpuColor>,
    /// Selected search match background color.
    pub search_selected_background: Option<GpuColor>,
}
impl Default for GpuAppearance {
    fn default() -> Self {
        Self {
            background_opacity: 1.0,
            background_opacity_cells: false,
            cursor_opacity: 1.0,
            minimum_contrast: 1.0,
            selection_foreground: None,
            selection_background: None,
            search_foreground: None,
            search_background: None,
            search_selected_foreground: None,
            search_selected_background: None,
        }
    }
}
impl GpuAppearance {
    pub(super) fn native(&self) -> Result<NativeAppearance> {
        if !self.background_opacity.is_finite()
            || !(0.0..=1.0).contains(&self.background_opacity)
            || !self.cursor_opacity.is_finite()
            || !(0.0..=1.0).contains(&self.cursor_opacity)
        {
            return Err(GpuError::new(
                GpuErrorKind::InvalidInput,
                "renderer opacity must be finite and within 0..=1",
            ));
        }
        if !self.minimum_contrast.is_finite() || !(1.0..=21.0).contains(&self.minimum_contrast) {
            return Err(GpuError::new(
                GpuErrorKind::InvalidInput,
                "minimum contrast must be finite and within 1..=21",
            ));
        }
        Ok(NativeAppearance {
            background_opacity: self.background_opacity,
            cursor_opacity: self.cursor_opacity,
            minimum_contrast: self.minimum_contrast,
            background_opacity_cells: u32::from(self.background_opacity_cells),
            selection_foreground: GpuColor::encode(self.selection_foreground),
            selection_background: GpuColor::encode(self.selection_background),
            search_foreground: GpuColor::encode(self.search_foreground),
            search_background: GpuColor::encode(self.search_background),
            search_selected_foreground: GpuColor::encode(self.search_selected_foreground),
            search_selected_background: GpuColor::encode(self.search_selected_background),
        })
    }
}
