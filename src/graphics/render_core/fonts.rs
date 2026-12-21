//! Font inspection for hosts that supply font files as bytes.
use crate::{Error, Result};
use cosmic_text::fontdb;

/// Whole-pixel cell geometry for `RenderOptions`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellMetrics {
    pub cell_width: u32,
    pub cell_height: u32,
    pub baseline: f32,
}

impl CellMetrics {
    /// Measure the first face of a TrueType or OpenType file at a pixel size.
    /// `line_height` multiplies the size; `None` uses the font's own height.
    pub fn measure(font: &[u8], font_size: f32, line_height: Option<f32>) -> Result<Self> {
        let font = swash::FontRef::from_index(font, 0).ok_or_else(unsupported)?;
        let metrics = font.metrics(&[]).scale(font_size);
        let natural = metrics.ascent + metrics.descent + metrics.leading;
        let height = line_height
            .map_or(natural, |factor| factor * font_size)
            .ceil()
            .max(1.0);
        let width = font
            .glyph_metrics(&[])
            .scale(font_size)
            .advance_width(font.charmap().map('M'))
            .round()
            .max(1.0);
        if !height.is_finite() || !width.is_finite() {
            return Err(Error::invalid("the font size or line height is not valid"));
        }
        Ok(Self {
            cell_width: width as u32,
            cell_height: height as u32,
            baseline: ((height - natural) / 2.0 + metrics.leading / 2.0 + metrics.ascent)
                .round()
                .clamp(0.0, height),
        })
    }
}

/// Family names in a font file, for `font_family` and `fallback_families`.
pub fn font_families(font: &[u8]) -> Result<Vec<String>> {
    let mut database = fontdb::Database::new();
    database.load_font_data(font.to_vec());
    let mut names: Vec<String> = Vec::new();
    for face in database.faces() {
        if let Some((name, _)) = face.families.first()
            && !names.contains(name)
        {
            names.push(name.clone());
        }
    }
    if names.is_empty() {
        return Err(unsupported());
    }
    Ok(names)
}

fn unsupported() -> Error {
    Error::invalid("expected an uncompressed TrueType or OpenType font, not WOFF or WOFF2")
}
