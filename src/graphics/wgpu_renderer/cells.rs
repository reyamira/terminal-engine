use super::GpuRenderer;
use crate::{Result, Session};

impl GpuRenderer {
    /// Anchor a presentation-only animation to a rectangle of printed ASCII on the
    /// primary screen. Coordinates start at the top left of the live grid; negative
    /// rows address retained history. The returned ID belongs to this renderer.
    /// Up to 32 regions, 256 rows each and 131,072 cells total can be registered.
    /// The newest region wins where frames overlap.
    pub fn anchor_cells(
        &mut self,
        session: &mut Session,
        column: u32,
        row: i32,
        columns: u32,
        rows: u32,
    ) -> Result<u32> {
        self.scene
            .cell_regions
            .add(session, column, row, columns, rows)
    }

    /// `Some(true)` if any part is visible, `Some(false)` while out of view,
    /// `None` after expiry or removal. Check this before generating another frame.
    /// Render the originating session, not a detached frame or independent view.
    pub fn cell_visibility(&mut self, session: &mut Session, id: u32) -> Result<Option<bool>> {
        self.scene.cell_regions.visibility(session, id)
    }

    /// Replace the glyphs and foregrounds at the next draw, leaving selection and
    /// copied text intact. Supply exactly the registered dimensions. Each ASCII
    /// row starts in the terminal foreground and accepts SGR 38;2;R;G;B, 39 and 0.
    /// An invalid frame leaves the previous frame intact.
    pub fn set_cell_frame(&mut self, id: u32, lines: &[impl AsRef<str>]) -> Result<()> {
        self.scene.cell_regions.set_frame(id, lines)
    }

    /// Release the anchor and reveal the static cells on the next draw.
    pub fn remove_cells(&mut self, id: u32) {
        if self.scene.cell_regions.remove(id) {
            self.scene.invalidate();
        }
    }
}
