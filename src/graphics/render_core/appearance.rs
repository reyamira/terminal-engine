use super::{RenderOptions, search::SearchHighlight};
use crate::{FrameCell, Result};

/// A style color, resolved after the terminal applies inverse video.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellColor {
    /// Explicit sRGB color.
    Rgb(u8, u8, u8),
    CellForeground,
    CellBackground,
}

impl CellColor {
    pub fn resolve(self, foreground: u32, background: u32) -> u32 {
        match self {
            Self::Rgb(r, g, b) => (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
            Self::CellForeground => foreground,
            Self::CellBackground => background,
        }
    }
}

/// Renderer-only opacity, contrast, and cell-relative highlight colors.
///
/// Unset selection colors retain `RenderOptions` selection colors. Unset search
/// colors use Ghostty's default search colors. Terminal theme colors stay intact.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Appearance {
    pub background_opacity: f64,
    /// Apply background opacity to explicit cell backgrounds, except highlights
    /// and inverse-video cells, which stay opaque.
    pub background_opacity_cells: bool,
    pub cursor_opacity: f64,
    /// Minimum text contrast ratio, from one through 21.
    pub minimum_contrast: f32,
    /// Foreground alpha for faint cells, including their decorations.
    pub faint_opacity: f64,
    pub selection_foreground: Option<CellColor>,
    pub selection_background: Option<CellColor>,
    pub search_foreground: Option<CellColor>,
    pub search_background: Option<CellColor>,
    pub search_selected_foreground: Option<CellColor>,
    pub search_selected_background: Option<CellColor>,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            background_opacity: 1.0,
            background_opacity_cells: false,
            cursor_opacity: 1.0,
            minimum_contrast: 1.0,
            faint_opacity: 0.5,
            selection_foreground: None,
            selection_background: None,
            search_foreground: None,
            search_background: None,
            search_selected_foreground: None,
            search_selected_background: None,
        }
    }
}

impl Appearance {
    pub(crate) fn validate(&self) -> Result<()> {
        if [
            self.background_opacity,
            self.cursor_opacity,
            self.faint_opacity,
        ]
        .iter()
        .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
        {
            return Err(crate::Error::invalid(
                "renderer opacity must be finite and within 0..=1",
            ));
        }
        if !self.minimum_contrast.is_finite() || !(1.0..=21.0).contains(&self.minimum_contrast) {
            return Err(crate::Error::invalid(
                "minimum contrast must be finite and within 1..=21",
            ));
        }
        Ok(())
    }

    /// Alpha of the viewport and padding background.
    pub(crate) fn background_alpha(&self) -> u8 {
        (self.background_opacity * 255.0).round() as u8
    }

    pub(crate) fn cursor_alpha(&self) -> u8 {
        (self.cursor_opacity * 255.0).ceil() as u8
    }

    pub(crate) fn foreground_alpha(&self, faint: bool) -> u8 {
        if faint {
            (self.faint_opacity * 255.0).ceil() as u8
        } else {
            255
        }
    }

    /// Zero means no cell fill: the viewport background or image shows through.
    pub(crate) fn cell_background_alpha(
        &self,
        explicit_background: bool,
        inverse: bool,
        highlighted: bool,
    ) -> u8 {
        if highlighted || inverse {
            255
        } else if explicit_background {
            if self.background_opacity_cells {
                // Ghostty truncates explicit-cell alpha, but rounds global alpha.
                (self.background_opacity * 255.0) as u8
            } else {
                255
            }
        } else {
            0
        }
    }

    /// Recover the undimmed foreground without changing captured display RGB.
    pub(crate) fn cell_foreground(cell: &FrameCell) -> u32 {
        cell.pre_faint_foreground.unwrap_or(cell.fg)
    }

    pub(crate) fn highlight_colors(
        &self,
        selected: bool,
        search: Option<SearchHighlight>,
        foreground: u32,
        background: u32,
        selection_foreground: u32,
        selection_background: u32,
    ) -> (u32, u32) {
        let (fg, bg) = if selected {
            (self.selection_foreground, self.selection_background)
        } else {
            return match search {
                Some(SearchHighlight::Match) => (
                    self.search_foreground
                        .unwrap_or(CellColor::Rgb(0, 0, 0))
                        .resolve(foreground, background),
                    self.search_background
                        .unwrap_or(CellColor::Rgb(0xff, 0xe0, 0x82))
                        .resolve(foreground, background),
                ),
                Some(SearchHighlight::ActiveMatch) => (
                    self.search_selected_foreground
                        .unwrap_or(CellColor::Rgb(0, 0, 0))
                        .resolve(foreground, background),
                    self.search_selected_background
                        .unwrap_or(CellColor::Rgb(0xf2, 0xa5, 0x7e))
                        .resolve(foreground, background),
                ),
                None => (foreground, background),
            };
        };
        (
            fg.map_or(selection_foreground, |color| {
                color.resolve(foreground, background)
            }),
            bg.map_or(selection_background, |color| {
                color.resolve(foreground, background)
            }),
        )
    }

    pub(crate) fn background_luminance(
        &self,
        background: u32,
        alpha: u8,
        default_background: u32,
    ) -> f32 {
        let alpha = f32::from(alpha) / 255.0;
        luminance(background) * alpha
            + luminance(default_background) * f32::from(self.background_alpha()) / 255.0
                * (1.0 - alpha)
    }

    pub(super) fn contrasted_color(
        &self,
        foreground: u32,
        foreground_alpha: u8,
        background: u32,
        background_alpha: u8,
        default_background: u32,
    ) -> (u32, u8) {
        if self.minimum_contrast <= 1.0 {
            return (foreground, foreground_alpha);
        }
        // The native shader compares linear, premultiplied colors, before
        // antialiasing. A contrast replacement is deliberately fully opaque.
        let fg = luminance(foreground) * (f32::from(foreground_alpha) / 255.0);
        let bg = self.background_luminance(background, background_alpha, default_background);
        if contrast(fg, bg) >= self.minimum_contrast {
            (foreground, foreground_alpha)
        } else if contrast(1.0, bg) > contrast(0.0, bg) {
            (0xffffff, 255)
        } else {
            (0, 255)
        }
    }
}

impl RenderOptions {
    /// Shared text and image-layer policy: foreground, background, and their alpha.
    /// Paint a cell background only when its returned alpha is nonzero.
    pub(crate) fn cell_colors(
        &self,
        cell: &FrameCell,
        search: Option<SearchHighlight>,
        default_background: u32,
    ) -> (u32, u32, u8, u8) {
        let (fg, bg, alpha, bg_alpha) =
            self.uncontrasted_cell_colors(cell, search, default_background);
        let (fg, alpha) = if cell.text.chars().next().is_some_and(no_minimum_contrast) {
            (fg, alpha)
        } else {
            self.appearance
                .contrasted_color(fg, alpha, bg, bg_alpha, default_background)
        };
        (fg, bg, alpha, bg_alpha)
    }

    /// Decorations use the same faint alpha, but do not exempt graphic cells
    /// from minimum contrast. `color` supplies an explicit underline color.
    pub(crate) fn decoration_color(
        &self,
        cell: &FrameCell,
        search: Option<SearchHighlight>,
        default_background: u32,
        color: Option<u32>,
    ) -> (u32, u8) {
        let (fg, bg, alpha, bg_alpha) =
            self.uncontrasted_cell_colors(cell, search, default_background);
        self.appearance.contrasted_color(
            color.unwrap_or(fg),
            alpha,
            bg,
            bg_alpha,
            default_background,
        )
    }

    fn uncontrasted_cell_colors(
        &self,
        cell: &FrameCell,
        search: Option<SearchHighlight>,
        default_background: u32,
    ) -> (u32, u32, u8, u8) {
        let (fg, bg) = self.appearance.highlight_colors(
            cell.selected,
            search,
            Appearance::cell_foreground(cell),
            cell.bg,
            self.selection_foreground,
            self.selection_background,
        );
        // Old captured/manual frames contain display RGB only. Do not dim that
        // value a second time; new native captures retain the undimmed value.
        let faint = cell.faint
            && (cell.pre_faint_foreground.is_some() || cell.selected || search.is_some());
        let alpha = self.appearance.foreground_alpha(faint);
        let bg_alpha = self.appearance.cell_background_alpha(
            cell.background_explicit || cell.bg != default_background,
            cell.inverse,
            cell.selected || search.is_some(),
        );
        (fg, bg, alpha, bg_alpha)
    }
}

pub(crate) fn luminance(rgb: u32) -> f32 {
    let linear = |shift: u32| fast_srgb8::srgb8_to_f32((rgb >> shift) as u8);
    0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
}

fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn no_minimum_contrast(codepoint: char) -> bool {
    matches!(codepoint as u32,
        0x2500..=0x259f | 0x1fb00..=0x1fbff | 0x1cc00..=0x1cebf | 0xe0b0..=0xe0d7)
}

/// Ghostty's linear-corrected mask preserves the perceived weight of sRGB text.
/// Foreground and background luminance are premultiplied, before glyph coverage.
pub(crate) fn corrected_coverage(coverage: f32, foreground: f32, background: f32) -> f32 {
    if coverage <= 0.0 || coverage >= 1.0 || (foreground - background).abs() <= 0.001 {
        return coverage;
    }
    let encode = |v: f32| {
        if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    let blended = encode(foreground) * coverage + encode(background) * (1.0 - coverage);
    let blended = if blended <= 0.04045 {
        blended / 12.92
    } else {
        ((blended + 0.055) / 1.055).powf(2.4)
    };
    ((blended - background) / (foreground - background)).clamp(0.0, 1.0)
}

/// Composite straight linear RGB into standard sRGB-premultiplied bytes.
pub(crate) fn blend_pixel(target: &mut [u8], source: [f32; 3], alpha: f32) {
    if alpha == 0.0 {
        return;
    }
    if alpha == 1.0 {
        for channel in 0..3 {
            target[channel] = fast_srgb8::f32_to_srgb8(source[channel]);
        }
        target[3] = 255;
        return;
    }
    let destination_alpha = f32::from(target[3]) / 255.0;
    let out_alpha = alpha + destination_alpha * (1.0 - alpha);
    for channel in 0..3 {
        let destination = if destination_alpha == 0.0 {
            0.0
        } else {
            fast_srgb8::srgb8_to_f32((f32::from(target[channel]) / destination_alpha).round() as u8)
                * destination_alpha
        };
        let straight = fast_srgb8::f32_to_srgb8(
            (source[channel] * alpha + destination * (1.0 - alpha)) / out_alpha,
        );
        target[channel] = (f32::from(straight) * out_alpha).round() as u8;
    }
    target[3] = (out_alpha * 255.0).round() as u8;
}

#[cfg(test)]
#[path = "appearance_tests.rs"]
mod tests;
