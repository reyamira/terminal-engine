//! The text that needs fonts, for hosts that load fallback fonts on demand.
use super::GpuRenderer;

impl GpuRenderer {
    /// Record the text for [`Self::rendered_text`], or free it.
    ///
    /// Set this before an update. It survives reconfiguration and recovery.
    /// Enabling redraws every row on the next update that is not held.
    pub fn set_track_font_text(&mut self, tracked: bool) {
        if tracked == self.scene.track_font_text {
            return;
        }
        self.scene.track_font_text = tracked;
        if tracked {
            self.scene.invalidate();
        } else {
            for row in &mut self.scene.rows {
                row.font_text = None;
            }
        }
    }

    /// Shape and redraw every row on the next update that is not held by
    /// synchronized output. A hold keeps its pixels, unlike [`Self::invalidate`].
    pub fn request_font_refresh(&mut self) {
        self.scene.invalidate();
    }

    /// The text that font glyphs drew, as `[row, count, codepoints...]` per row.
    ///
    /// Covers the rows that the last update drew, or every row when `full`. A row
    /// without font glyphs has a zero count. Text includes cell animations and
    /// composition. It omits cells that contain only U+0020, glyphs drawn as
    /// geometry and the cursor's own glyph.
    /// Read it after an update draws and before the next update or cache trim.
    /// It is empty unless [`Self::set_track_font_text`] is on.
    pub fn rendered_text(&self, full: bool) -> Vec<u32> {
        let mut output = Vec::new();
        if !self.scene.track_font_text {
            return output;
        }
        let mut append = |y: usize| {
            output.push(y as u32);
            let count = output.len();
            output.push(0);
            let text = self.scene.rows[y].font_text.iter();
            output.extend(text.flat_map(|text| text.chars()).map(u32::from));
            output[count] = (output.len() - count - 1) as u32;
        };
        if full {
            (0..self.scene.rows.len()).for_each(&mut append);
        } else {
            self.scene.dirty.iter().copied().for_each(&mut append);
        }
        output
    }
}
