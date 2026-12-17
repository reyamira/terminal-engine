use super::text_raster::TextRasterizer;
use super::{EmojiPresentation, RenderOptions, ShapingBoundary};
#[cfg(feature = "render-gpu")]
use crate::ErrorKind;
use crate::{Error, Result};
#[cfg(feature = "render-gpu")]
use cosmic_text::{Buffer, CacheKey, Metrics, SwashContent};
use cosmic_text::{FontSystem, Hinting, LayoutGlyph, ShapeLine, ShapeSpan, Shaping, Wrap};
#[cfg(feature = "render-gpu")]
use glyphon::{ContentType, CustomGlyph, RasterizedCustomGlyph};
#[cfg(feature = "render-gpu")]
use std::{cell::OnceCell, rc::Weak};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    rc::Rc,
    sync::Arc,
};

const MAX_CACHED_RUNS: usize = 1024;
const MAX_CACHED_BYTES: usize = 8 * 1024 * 1024;
#[cfg(feature = "render-gpu")]
const MAX_CACHED_RASTERS: usize = 8192;

mod selection;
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
    pub swash: TextRasterizer,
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
    selection: selection::FontSelection,
    shapes: HashMap<u64, Vec<Rc<CachedRun>>>,
    recent: VecDeque<Rc<CachedRun>>,
    cached_bytes: usize,
}

impl TextResources {
    #[cfg(any(feature = "render-cpu", test))]
    pub fn new(options: &RenderOptions) -> Result<Self> {
        options.validate()?;
        let font_data = options
            .font_files
            .iter()
            .map(|path| std::fs::read(path).map(Arc::new).map_err(Error::from))
            .collect::<Result<Vec<_>>>()?;
        Self::new_with_fonts(options, font_data)
    }

    pub fn new_with_fonts(options: &RenderOptions, font_data: Vec<Arc<Vec<u8>>>) -> Result<Self> {
        options.validate()?;
        let (fonts, selection, grid_metrics) = selection::FontSelection::new(options, font_data)?;
        let mut retained_options = options.clone();
        retained_options.background_image = None;
        retained_options.font_files.clear();
        Ok(Self {
            fonts,
            #[cfg(feature = "render-gpu")]
            empty: Buffer::new_empty(Metrics::new(options.font_size, options.cell_height as f32)),
            swash: TextRasterizer::new(options),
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
            options: retained_options,
            selection,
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
        let (attrs, weight) =
            self.selection
                .attributes(&mut self.fonts, &self.options, text, anchors, bold, italic);
        let typography = &self.options.typography;
        // Terminal cells already have physical order. Keep paragraph bidi off.
        let mut line = ShapeLine::new(&mut self.fonts, "", &attrs, Shaping::Advanced, 8);
        if typography.shaping_boundary == ShapingBoundary::Cell {
            for pair in anchors.windows(2) {
                line.spans.push(ShapeSpan::new(
                    &mut self.fonts,
                    text,
                    &attrs,
                    pair[0].0..pair[1].0,
                    false,
                    0.into(),
                    Shaping::Advanced,
                ));
            }
        } else {
            line.spans.push(ShapeSpan::new(
                &mut self.fonts,
                text,
                &attrs,
                0..text.len(),
                false,
                0.into(),
                Shaping::Advanced,
            ));
        }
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
            // Face matching can use a nearby static weight. Keep the requested
            // weight for variable-font rasterization and synthetic bold.
            glyph.font_weight = weight;
            let anchor = anchors
                .partition_point(|(byte, _)| *byte <= glyph.start)
                .saturating_sub(1);
            glyph.x += anchors[anchor].1 as f32 * self.options.cell_width as f32
                - cluster_left[&glyph.start]
                + typography.offset_x;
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
        self.swash = TextRasterizer::new(&self.options);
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

pub(crate) type SharedText = Rc<RefCell<TextResources>>;

#[cfg(test)]
#[path = "shaping_tests.rs"]
mod tests;
