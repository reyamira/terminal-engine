use crate::{CELL_H, CELL_W, FONT_SIZE};
use render_common::Result;
use std::{collections::HashMap, rc::Rc};
use sugarloaf_grid::grid::atlas::GlyphKey;
use swash::{
    CacheKey, FontRef,
    scale::{Render, ScaleContext, Source, StrikeWith, image::Image},
};

const SHAPE_ENTRIES: usize = 512;
const SHAPE_TEXT_BYTES: usize = 256 * 1024;
const FALLBACK_ENTRIES: usize = 256;
const FALLBACK_TEXT_BYTES: usize = 16 * 1024;
const MAX_CACHED_TEXT: usize = 4096;

struct Font {
    data: Vec<u8>,
    index: u32,
    offset: u32,
    key: CacheKey,
}
impl Font {
    fn as_ref(&self) -> FontRef<'_> {
        FontRef {
            data: &self.data,
            offset: self.offset,
            key: self.key,
        }
    }
    fn covers(&self, text: &str) -> bool {
        text.chars()
            .all(|c| matches!(c, '\u{fe0f}' | '\u{200d}') || self.as_ref().charmap().map(c) != 0)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ShapedGlyph {
    pub glyph: u32,
    pub column: u32,
    pub x: i16,
    pub y: i16,
}

pub(super) struct Fonts {
    db: fontdb::Database,
    loaded: Vec<Font>,
    ids: HashMap<fontdb::ID, usize>,
    primary: [usize; 4],
    fallback: HashMap<(String, bool, bool), usize>,
    scale: ScaleContext,
    rasters: HashMap<GlyphKey, Rc<Image>>,
    shapes: HashMap<(usize, String, Vec<(u32, u32)>, u32), Rc<Vec<ShapedGlyph>>>,
    shape_bytes: usize,
    fallback_bytes: usize,
}
impl Fonts {
    pub fn new() -> Result<Self> {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let mut fonts = Self {
            db,
            loaded: Vec::new(),
            ids: HashMap::new(),
            primary: [0; 4],
            fallback: HashMap::new(),
            scale: ScaleContext::new(),
            rasters: HashMap::new(),
            shapes: HashMap::new(),
            shape_bytes: 0,
            fallback_bytes: 0,
        };
        for style in 0..4 {
            let id = fonts
                .db
                .query(&fontdb::Query {
                    families: &[
                        fontdb::Family::Name("FantasqueSansM Nerd Font Mono"),
                        fontdb::Family::Name("DejaVu Sans Mono"),
                        fontdb::Family::Monospace,
                    ],
                    weight: if style & 1 != 0 {
                        fontdb::Weight::BOLD
                    } else {
                        fontdb::Weight::NORMAL
                    },
                    style: if style & 2 != 0 {
                        fontdb::Style::Italic
                    } else {
                        fontdb::Style::Normal
                    },
                    ..Default::default()
                })
                .ok_or("a monospace system font is required")?;
            fonts.primary[style] = fonts.load(id)?;
        }
        Ok(fonts)
    }
    fn load(&mut self, id: fontdb::ID) -> Result<usize> {
        if let Some(&index) = self.ids.get(&id) {
            return Ok(index);
        }
        let font = self
            .db
            .with_face_data(id, |data, index| {
                let font = FontRef::from_index(data, index as usize)?;
                Some(Font {
                    data: data.to_vec(),
                    index,
                    offset: font.offset,
                    key: CacheKey::new(),
                })
            })
            .flatten()
            .ok_or("cannot load system font")?;
        let index = self.loaded.len();
        self.loaded.push(font);
        self.ids.insert(id, index);
        Ok(index)
    }
    pub fn choose(&mut self, text: &str, bold: bool, italic: bool) -> Result<usize> {
        let primary = self.primary[bold as usize | ((italic as usize) << 1)];
        if self.loaded[primary].covers(text) {
            return Ok(primary);
        }
        let key = (text.to_owned(), bold, italic);
        if let Some(&font) = self.fallback.get(&key) {
            return Ok(font);
        }
        let id = self.db.faces().find_map(|face| {
            self.db
                .with_face_data(face.id, |data, index| {
                    let face_ref = rustybuzz::Face::from_slice(data, index)?;
                    text.chars()
                        .all(|c| {
                            matches!(c, '\u{fe0f}' | '\u{200d}')
                                || face_ref.glyph_index(c).is_some()
                        })
                        .then_some(face.id)
                })
                .flatten()
        });
        let font = if let Some(id) = id {
            let family = self
                .db
                .face(id)
                .and_then(|face| face.families.first())
                .map(|(name, _)| name.clone());
            let styled = family
                .as_ref()
                .and_then(|name| {
                    self.db.query(&fontdb::Query {
                        families: &[fontdb::Family::Name(name)],
                        weight: if bold {
                            fontdb::Weight::BOLD
                        } else {
                            fontdb::Weight::NORMAL
                        },
                        style: if italic {
                            fontdb::Style::Italic
                        } else {
                            fontdb::Style::Normal
                        },
                        ..Default::default()
                    })
                })
                .unwrap_or(id);
            let font = self.load(styled)?;
            if self.loaded[font].covers(text) {
                font
            } else {
                self.load(id)?
            }
        } else {
            eprintln!("fidelity: no installed font covers {text:?}");
            primary
        };
        if text.len() <= MAX_CACHED_TEXT {
            if self.fallback.len() >= FALLBACK_ENTRIES
                || self.fallback_bytes + text.len() > FALLBACK_TEXT_BYTES
            {
                self.fallback.clear();
                self.fallback_bytes = 0;
            }
            self.fallback_bytes += text.len();
            self.fallback.insert(key, font);
        }
        Ok(font)
    }
    /// Byte-to-cell mapping preserves the terminal grid while a cluster can span cells.
    pub fn shape(
        &mut self,
        font: usize,
        text: &str,
        columns: &[(u32, u32)],
        end_column: u32,
    ) -> Result<Rc<Vec<ShapedGlyph>>> {
        let key = (font, text.to_owned(), columns.to_vec(), end_column);
        if let Some(shape) = self.shapes.get(&key) {
            return Ok(shape.clone());
        }
        let loaded = &self.loaded[font];
        let face = rustybuzz::Face::from_slice(&loaded.data, loaded.index)
            .ok_or("invalid shaping font")?;
        let scale = FONT_SIZE / face.units_per_em() as f32;
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        let rtl = buffer.direction() == rustybuzz::Direction::RightToLeft;
        let shaped = rustybuzz::shape(&face, &[], buffer);
        let mut glyphs = Vec::with_capacity(shaped.len());
        let mut cluster = u32::MAX;
        let mut x = 0.0f32;
        // Rustybuzz already returns RTL glyphs in visual order. Keep its advances
        // intact, and align that entire span to its reserved terminal cells.
        let rtl_start = if rtl {
            end_column as f32 * CELL_W
                - shaped
                    .glyph_positions()
                    .iter()
                    .map(|p| p.x_advance as f32 * scale)
                    .sum::<f32>()
        } else {
            0.0
        };
        for (info, pos) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
            if !rtl && info.cluster != cluster {
                cluster = info.cluster;
                x = 0.0;
            }
            let cell = columns
                .partition_point(|&(byte, _)| byte <= info.cluster)
                .saturating_sub(1);
            let origin = if rtl {
                rtl_start + x
            } else {
                columns[cell].1 as f32 * CELL_W + x
            };
            let column = (origin / CELL_W).floor().max(0.0) as u32;
            glyphs.push(ShapedGlyph {
                glyph: info.glyph_id,
                column,
                x: (origin - column as f32 * CELL_W + pos.x_offset as f32 * scale).round() as i16,
                y: (pos.y_offset as f32 * scale).round() as i16,
            });
            x += pos.x_advance as f32 * scale;
        }
        let glyphs = Rc::new(glyphs);
        if text.len() <= MAX_CACHED_TEXT {
            if self.shapes.len() >= SHAPE_ENTRIES
                || self.shape_bytes + text.len() > SHAPE_TEXT_BYTES
            {
                self.shapes.clear();
                self.shape_bytes = 0;
            }
            self.shape_bytes += text.len();
            self.shapes.insert(key, glyphs.clone());
        }
        Ok(glyphs)
    }
    pub fn raster(&mut self, key: GlyphKey) -> Rc<Image> {
        if let Some(image) = self.rasters.get(&key) {
            return image.clone();
        }
        let font = self.loaded[key.font_id as usize].as_ref();
        let mut scaler = self.scale.builder(font).size(FONT_SIZE).hint(true).build();
        let image = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ])
        .format(swash::zeno::Format::Alpha)
        .render(&mut scaler, key.glyph_id as u16)
        .unwrap_or_default();
        let image = Rc::new(image);
        self.rasters.insert(key, image.clone());
        image
    }
    pub fn bearing_y(top: i32) -> i16 {
        (CELL_H as i32 - 16 + top) as i16
    }
}
