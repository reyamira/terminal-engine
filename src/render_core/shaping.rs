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
use std::{cell::OnceCell, rc::Weak};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    rc::Rc,
};

const MAX_CACHED_RUNS: usize = 1024;
const MAX_CACHED_BYTES: usize = 8 * 1024 * 1024;
#[cfg(feature = "render-gpu")]
const MAX_CACHED_RASTERS: usize = 8192;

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
#[cfg(feature = "render-gpu")]
struct CachedRaster {
    id: u16,
    left: i32,
    top: i32,
    width: u32,
    height: u32,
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
    raster_ids: HashMap<CacheKey, Option<CachedRaster>>,
    #[cfg(feature = "render-gpu")]
    raster_bytes: usize,
    #[cfg(feature = "render-gpu")]
    raster_epoch: u64,
    #[cfg(feature = "render-gpu")]
    prepared_runs: Vec<Weak<ShapedRun>>,
    #[cfg(feature = "render-gpu")]
    has_unused_rasters: bool,
    #[cfg(feature = "render-gpu")]
    raster_exhausted: bool,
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
            #[cfg(feature = "render-gpu")]
            raster_epoch: 0,
            #[cfg(feature = "render-gpu")]
            prepared_runs: Vec::new(),
            #[cfg(feature = "render-gpu")]
            has_unused_rasters: false,
            #[cfg(feature = "render-gpu")]
            raster_exhausted: false,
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
    pub fn raster_epoch(&self) -> u64 {
        self.raster_epoch
    }

    #[cfg(feature = "render-gpu")]
    pub fn cache_needs_trim(&mut self) -> bool {
        if self.raster_exhausted {
            return true;
        }
        let unused = &mut self.has_unused_rasters;
        self.prepared_runs.retain(|run| {
            let alive = run.strong_count() != 0;
            *unused |= !alive;
            alive
        });
        (self.raster_ids.len() >= MAX_CACHED_RASTERS
            || self.raster_bytes >= MAX_CACHED_BYTES.min(self.options.max_svg_bytes) / 2)
            && (self.has_unused_rasters
                || self
                    .recent
                    .iter()
                    .any(|cached| Rc::strong_count(&cached.run) == 1))
    }

    /// Clear shape handles together with raster ids. Renderers must invalidate
    /// their scene when this epoch changes before using any retained custom ids.
    #[cfg(feature = "render-gpu")]
    pub fn trim_caches(&mut self) {
        self.shapes = HashMap::new();
        self.recent = VecDeque::new();
        self.cached_bytes = 0;
        self.rasters = Vec::new();
        self.raster_ids = HashMap::new();
        self.raster_bytes = 0;
        self.swash = SwashCache::new();
        self.raster_epoch = self.raster_epoch.wrapping_add(1);
        self.prepared_runs = Vec::new();
        self.has_unused_rasters = false;
        self.raster_exhausted = false;
    }

    /// Payload and container estimate; font files and allocator overhead are excluded.
    #[cfg(feature = "render-gpu")]
    pub fn cache_bytes(&self) -> u64 {
        let rasters = self
            .rasters
            .iter()
            .map(|raster| raster.data.capacity())
            .sum::<usize>();
        self.cached_bytes
            .saturating_add(rasters)
            .saturating_add(self.rasters.capacity() * std::mem::size_of::<RasterizedCustomGlyph>())
            .saturating_add(
                self.raster_ids.capacity()
                    * std::mem::size_of::<(CacheKey, Option<CachedRaster>)>(),
            )
            .saturating_add(self.prepared_runs.capacity() * std::mem::size_of::<Weak<ShapedRun>>())
            as u64
    }

    #[cfg(feature = "render-gpu")]
    pub fn prepare_custom(&mut self, run: &Rc<ShapedRun>) -> Result<()> {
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
            if !self.raster_ids.contains_key(&physical.cache_key) {
                // The retained raster already owns the pixels. Caching a second
                // Swash image would duplicate every glyph and grow without bound.
                let Some(image) = self
                    .swash
                    .get_image_uncached(&mut self.fonts, physical.cache_key)
                else {
                    self.raster_ids.insert(physical.cache_key, None);
                    continue;
                };
                if image.placement.width == 0 || image.placement.height == 0 {
                    self.raster_ids.insert(physical.cache_key, None);
                    continue;
                }
                let id = u16::try_from(self.rasters.len()).map_err(|_| {
                    self.raster_exhausted = true;
                    Error::new(ErrorKind::LimitExceeded, "glyph atlas exhausted")
                })?;
                self.options
                    .check_pixels(image.placement.width, image.placement.height)?;
                if let Err(error) = self
                    .options
                    .check_bytes(self.raster_bytes, image.data.len())
                {
                    // A partly prepared frame must not leave the next update
                    // stuck behind its now-full cache, even while runs are held.
                    self.raster_exhausted = true;
                    return Err(error);
                }
                let content_type = match image.content {
                    SwashContent::Mask => ContentType::Mask,
                    SwashContent::Color => ContentType::Color,
                    SwashContent::SubpixelMask => {
                        return Err(Error::new(
                            ErrorKind::Unsupported,
                            "unsupported subpixel raster",
                        ));
                    }
                };
                self.raster_bytes += image.data.len();
                self.raster_ids.insert(
                    physical.cache_key,
                    Some(CachedRaster {
                        id,
                        left: image.placement.left,
                        top: image.placement.top,
                        width: image.placement.width,
                        height: image.placement.height,
                    }),
                );
                self.rasters.push(RasterizedCustomGlyph {
                    data: image.data,
                    content_type,
                });
            }
            let Some(raster) = &self.raster_ids[&physical.cache_key] else {
                continue;
            };
            custom.push(CustomGlyph {
                id: raster.id,
                left: (physical.x + raster.left) as f32,
                top: (physical.y - raster.top) as f32,
                width: raster.width as f32,
                height: raster.height as f32,
                color: None,
                snap_to_physical_pixel: true,
                metadata: 0,
            });
        }
        let _ = run.custom.set(custom);
        self.prepared_runs.push(Rc::downgrade(run));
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
