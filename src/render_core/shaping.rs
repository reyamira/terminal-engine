use super::RenderOptions;
#[cfg(feature = "render-gpu")]
use crate::ErrorKind;
use crate::{Error, Result};
use cosmic_text::{
    Attrs, AttrsList, Family, FontSystem, Hinting, LayoutGlyph, ShapeLine, ShapeSpan, Shaping,
    Style, SwashCache, Weight, Wrap, fontdb,
};
#[cfg(feature = "render-gpu")]
use cosmic_text::{Buffer, CacheKey, Metrics, SwashContent};
#[cfg(feature = "render-gpu")]
use glyphon::{ContentType, CustomGlyph, RasterizedCustomGlyph};
#[cfg(feature = "render-gpu")]
use std::cell::OnceCell;
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    rc::Rc,
};

const MAX_CACHED_RUNS: usize = 1024;
const MAX_CACHED_BYTES: usize = 8 * 1024 * 1024;

pub(crate) struct ShapedRun {
    pub glyphs: Vec<LayoutGlyph>,
    #[cfg(feature = "render-gpu")]
    pub custom: OnceCell<Vec<CustomGlyph>>,
}
struct CachedRun {
    hash: u64,
    text: String,
    anchors: Vec<(usize, usize)>,
    bold: bool,
    italic: bool,
    run: Rc<ShapedRun>,
    bytes: usize,
}
/// Visible rows own handles independently of the bounded recent-shape cache.
pub(crate) struct TextResources {
    pub fonts: FontSystem,
    #[cfg(feature = "render-gpu")]
    pub empty: Buffer,
    pub swash: SwashCache,
    pub grid_metrics: qwertty_term_sprite::Metrics,
    #[cfg(feature = "render-gpu")]
    pub rasters: Vec<RasterizedCustomGlyph>,
    #[cfg(feature = "render-gpu")]
    raster_ids: HashMap<CacheKey, u16>,
    #[cfg(feature = "render-gpu")]
    raster_bytes: usize,
    options: RenderOptions,
    family: String,
    shapes: HashMap<u64, Vec<Rc<CachedRun>>>,
    recent: VecDeque<Rc<CachedRun>>,
    cached_bytes: usize,
}

impl TextResources {
    pub fn new(options: &RenderOptions) -> Result<Self> {
        options.validate()?;
        // Construct the database explicitly: FontSystem::new always loads system fonts.
        let mut database = fontdb::Database::new();
        if options.load_system_fonts {
            database.load_system_fonts();
        }
        for path in &options.font_files {
            database.load_font_file(path)?;
        }
        if database.faces().next().is_none() {
            return Err(Error::invalid(
                "rendering needs a system font or a supplied font file",
            ));
        }
        let fallback = database
            .faces()
            .find(|face| face.monospaced)
            .or_else(|| database.faces().next())
            .and_then(|face| face.families.first())
            .map(|family| family.0.clone())
            .ok_or_else(|| Error::invalid("rendering font has no family"))?;
        // Supplied files do not set generic families. Keep generics usable when
        // no platform font directories exist, and when a requested family is absent.
        for family in [
            fontdb::Family::Monospace,
            fontdb::Family::Serif,
            fontdb::Family::SansSerif,
        ] {
            if database
                .query(&fontdb::Query {
                    families: &[family],
                    ..Default::default()
                })
                .is_none()
            {
                match family {
                    fontdb::Family::Monospace => database.set_monospace_family(&fallback),
                    fontdb::Family::Serif => database.set_serif_family(&fallback),
                    fontdb::Family::SansSerif => database.set_sans_serif_family(&fallback),
                    _ => unreachable!(),
                }
            }
        }
        let requested = family(&options.font_family);
        let family = if database
            .query(&fontdb::Query {
                families: &[requested],
                ..Default::default()
            })
            .is_some()
        {
            options.font_family.clone()
        } else {
            "monospace".into()
        };
        let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), database);
        let primary = fonts
            .db()
            .query(&fontdb::Query {
                families: &[self::family(&family)],
                ..Default::default()
            })
            .and_then(|id| fonts.get_font(id, Weight::NORMAL))
            .ok_or_else(|| Error::invalid("rendering font could not be loaded"))?;
        let grid_metrics = grid_metrics(primary.metrics(), options);
        Ok(Self {
            fonts,
            #[cfg(feature = "render-gpu")]
            empty: Buffer::new_empty(Metrics::new(options.font_size, options.cell_height as f32)),
            swash: SwashCache::new(),
            grid_metrics,
            #[cfg(feature = "render-gpu")]
            rasters: Vec::new(),
            #[cfg(feature = "render-gpu")]
            raster_ids: HashMap::new(),
            #[cfg(feature = "render-gpu")]
            raster_bytes: 0,
            options: options.clone(),
            family,
            shapes: HashMap::new(),
            recent: VecDeque::new(),
            cached_bytes: 0,
        })
    }

    pub fn shape(
        &mut self,
        text: &str,
        anchors: &[(usize, usize)],
        bold: bool,
        italic: bool,
    ) -> Rc<ShapedRun> {
        let mut hasher = DefaultHasher::new();
        (text, anchors, bold, italic).hash(&mut hasher);
        let hash = hasher.finish();
        if let Some(cached) = self.shapes.get(&hash).and_then(|bucket| {
            bucket.iter().find(|cached| {
                cached.text == text
                    && cached.anchors == anchors
                    && cached.bold == bold
                    && cached.italic == italic
            })
        }) {
            return cached.run.clone();
        }
        let attrs = AttrsList::new(
            &Attrs::new()
                .family(family(&self.family))
                .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
                .style(if italic { Style::Italic } else { Style::Normal }),
        );
        // Terminal cells already have physical order. Ghostty also forces LTR
        // shaping: paragraph bidi reordering would move text out of its cells.
        // Use Cosmic's span shaper so joining, fallback and ligatures still run.
        let mut line = ShapeLine::new(&mut self.fonts, "", &attrs, Shaping::Advanced, 8);
        line.spans.push(ShapeSpan::new(
            &mut self.fonts,
            text,
            &attrs,
            0..text.len(),
            false,
            0.into(),
            Shaping::Advanced,
        ));
        let mut glyphs: Vec<_> = line
            .layout(
                self.options.font_size,
                None,
                Wrap::None,
                None,
                None,
                Hinting::default(),
            )
            .into_iter()
            .flat_map(|line| line.glyphs)
            .collect();
        let mut cluster_left = HashMap::<usize, f32>::new();
        for glyph in &glyphs {
            cluster_left
                .entry(glyph.start)
                .and_modify(|x| *x = x.min(glyph.x))
                .or_insert(glyph.x);
        }
        for glyph in &mut glyphs {
            let anchor = anchors
                .partition_point(|(byte, _)| *byte <= glyph.start)
                .saturating_sub(1);
            glyph.x += anchors[anchor].1 as f32 * self.options.cell_width as f32
                - cluster_left[&glyph.start];
        }
        let bytes = text.len()
            + std::mem::size_of_val(anchors)
            + glyphs.capacity() * std::mem::size_of::<LayoutGlyph>();
        #[cfg(feature = "render-gpu")]
        let bytes =
            bytes + glyphs.len().next_power_of_two().max(4) * std::mem::size_of::<CustomGlyph>();
        let run = Rc::new(ShapedRun {
            glyphs,
            #[cfg(feature = "render-gpu")]
            custom: OnceCell::new(),
        });
        let cache_limit = MAX_CACHED_BYTES.min(self.options.max_svg_bytes);
        if bytes <= cache_limit {
            while self.recent.len() >= MAX_CACHED_RUNS || self.cached_bytes + bytes > cache_limit {
                let old = self.recent.pop_front().unwrap();
                let bucket = self.shapes.get_mut(&old.hash).unwrap();
                bucket.retain(|entry| !Rc::ptr_eq(entry, &old));
                if bucket.is_empty() {
                    self.shapes.remove(&old.hash);
                }
                self.cached_bytes -= old.bytes;
            }
            let cached = Rc::new(CachedRun {
                hash,
                text: text.to_owned(),
                anchors: anchors.to_vec(),
                bold,
                italic,
                run: run.clone(),
                bytes,
            });
            self.shapes.entry(hash).or_default().push(cached.clone());
            self.recent.push_back(cached);
            self.cached_bytes += bytes;
        }
        run
    }

    #[cfg(feature = "render-gpu")]
    pub fn prepare_custom(&mut self, run: &ShapedRun) -> Result<()> {
        if run.custom.get().is_some() {
            return Ok(());
        }
        let mut custom = Vec::new();
        self.options.check_bytes(
            0,
            run.glyphs
                .len()
                .checked_mul(std::mem::size_of::<CustomGlyph>())
                .ok_or_else(super::options::limit)?,
        )?;
        for glyph in &run.glyphs {
            let physical = glyph.physical((0.0, self.options.baseline), 1.0);
            let Some(image) = self.swash.get_image(&mut self.fonts, physical.cache_key) else {
                continue;
            };
            if image.placement.width == 0 || image.placement.height == 0 {
                continue;
            }
            let id = if let Some(id) = self.raster_ids.get(&physical.cache_key) {
                *id
            } else {
                let id = u16::try_from(self.rasters.len())
                    .map_err(|_| Error::new(ErrorKind::LimitExceeded, "glyph atlas exhausted"))?;
                self.options
                    .check_pixels(image.placement.width, image.placement.height)?;
                self.options
                    .check_bytes(self.raster_bytes, image.data.len())?;
                self.rasters.push(RasterizedCustomGlyph {
                    data: image.data.clone(),
                    content_type: match image.content {
                        SwashContent::Mask => ContentType::Mask,
                        SwashContent::Color => ContentType::Color,
                        SwashContent::SubpixelMask => {
                            return Err(Error::new(
                                ErrorKind::Unsupported,
                                "unsupported subpixel raster",
                            ));
                        }
                    },
                });
                self.raster_bytes += image.data.len();
                self.raster_ids.insert(physical.cache_key, id);
                id
            };
            custom.push(CustomGlyph {
                id,
                left: (physical.x + image.placement.left) as f32,
                top: (physical.y - image.placement.top) as f32,
                width: image.placement.width as f32,
                height: image.placement.height as f32,
                color: None,
                snap_to_physical_pixel: true,
                metadata: 0,
            });
        }
        let _ = run.custom.set(custom);
        Ok(())
    }
}

fn grid_metrics(
    font: &cosmic_text::skrifa::metrics::Metrics,
    options: &RenderOptions,
) -> qwertty_term_sprite::Metrics {
    let scale = options.font_size / f32::from(font.units_per_em);
    let cap_height = font
        .cap_height
        .filter(|&height| height > 0.0)
        .unwrap_or(font.ascent * 0.75)
        * scale;
    let ex_height = font
        .x_height
        .filter(|&height| height > 0.0)
        .map_or(cap_height * 0.75, |height| height * scale);
    let underline_thickness = font
        .underline
        .filter(|line| line.thickness > 0.0)
        .map_or(ex_height * 0.15, |line| line.thickness * scale);
    let strike_thickness = font
        .strikeout
        .filter(|line| line.thickness > 0.0)
        .map_or(underline_thickness, |line| line.thickness * scale);
    let underline_position = font
        .underline
        .filter(|line| line.thickness != 0.0 || line.offset != 0.0)
        .map_or(-underline_thickness, |line| line.offset * scale);
    let strike_position = font
        .strikeout
        .filter(|line| line.thickness != 0.0 || line.offset != 0.0)
        .map_or((ex_height + strike_thickness) * 0.5, |line| {
            line.offset * scale
        });
    let mut metrics = qwertty_term_sprite::Metrics::simple(options.cell_width, options.cell_height);
    metrics.cell_baseline = options.baseline.round() as u32;
    // Ghostty rounds positions, but ceilings thickness to retain thin strokes.
    metrics.underline_position = (options.baseline - underline_position).round() as u32;
    metrics.underline_thickness = underline_thickness.ceil().max(1.0) as u32;
    metrics.strikethrough_position = (options.baseline - strike_position).round() as u32;
    metrics.strikethrough_thickness = strike_thickness.ceil().max(1.0) as u32;
    metrics.overline_position = 0;
    metrics.overline_thickness = metrics.underline_thickness;
    metrics.box_thickness = metrics.underline_thickness;
    metrics
}

fn family(name: &str) -> Family<'_> {
    match name {
        "monospace" => Family::Monospace,
        "serif" => Family::Serif,
        "sans-serif" => Family::SansSerif,
        "cursive" => Family::Cursive,
        "fantasy" => Family::Fantasy,
        name => Family::Name(name),
    }
}

pub(crate) type SharedText = Rc<RefCell<TextResources>>;

#[cfg(test)]
#[path = "shaping_tests.rs"]
mod tests;
