use render_common::Result;
use sugarloaf_grid::grid::{
    atlas::{AtlasSlot, GlyphKey, RasterizedGlyph},
    cell::{CellBg, CellText},
    cpu::CpuGridRenderer,
    webgpu::WgpuGridRenderer,
};
pub(super) enum Grid {
    Cpu(CpuGridRenderer),
    Gpu(WgpuGridRenderer),
}
impl Grid {
    pub(super) fn lookup(&self, key: GlyphKey, color: bool) -> Option<AtlasSlot> {
        match self {
            Self::Cpu(g) => {
                if color {
                    g.lookup_glyph_color(key)
                } else {
                    g.lookup_glyph(key)
                }
            }
            Self::Gpu(g) => {
                if color {
                    g.lookup_glyph_color(key)
                } else {
                    g.lookup_glyph(key)
                }
            }
        }
    }
    pub(super) fn insert(
        &mut self,
        key: GlyphKey,
        bitmap: RasterizedGlyph<'_>,
        color: bool,
    ) -> Result<AtlasSlot> {
        match self {
            Self::Cpu(g) => {
                if color {
                    g.insert_glyph_color(key, bitmap)
                } else {
                    g.insert_glyph(key, bitmap)
                }
            }
            Self::Gpu(g) => {
                if color {
                    g.insert_glyph_color(key, bitmap)
                } else {
                    g.insert_glyph(key, bitmap)
                }
            }
        }
        .ok_or_else(|| "Sugarloaf glyph atlas is full".into())
    }
    pub(super) fn write_row(&mut self, row: u32, bg: &[CellBg], fg: &[CellText]) {
        match self {
            Self::Cpu(g) => g.write_row(row, bg, fg),
            Self::Gpu(g) => g.write_row(row, bg, fg),
        }
    }
    pub(super) fn cursor(&mut self, block: &[CellText], cells: &[CellText]) {
        match self {
            Self::Cpu(g) => g.set_cursor(block, cells),
            Self::Gpu(g) => g.set_cursor(block, cells),
        }
    }
}
