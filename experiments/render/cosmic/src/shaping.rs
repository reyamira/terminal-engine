use crate::scene::{CELL_HEIGHT, CELL_WIDTH};
use cosmic_text::{
    Attrs, Buffer, CacheKey, Family, FontSystem, LayoutGlyph, Metrics, Shaping, Style, SwashCache,
    SwashContent, Weight, Wrap,
};
use glyphon::{ContentType, CustomGlyph, RasterizedCustomGlyph};
use render_common::Result;
use std::{
    cell::{OnceCell, RefCell},
    collections::{HashMap, VecDeque, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    rc::Rc,
};

const MAX_CACHED_RUNS: usize = 1024;
const MAX_CACHED_BYTES: usize = 8 * 1024 * 1024;

pub struct ShapedRun {
    pub glyphs: Vec<LayoutGlyph>,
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
/// Rows retain their own handles. A bounded FIFO lookup shares recent shapes
/// without retaining the text of every log line seen during the session.
pub struct TextResources {
    pub fonts: FontSystem,
    pub empty: Buffer,
    pub swash: SwashCache,
    pub rasters: Vec<RasterizedCustomGlyph>,
    raster_ids: HashMap<CacheKey, u16>,
    shapes: HashMap<u64, Vec<Rc<CachedRun>>>,
    recent: VecDeque<Rc<CachedRun>>,
    cached_bytes: usize,
}
impl Default for TextResources {
    fn default() -> Self {
        let mut fonts = FontSystem::new();
        let empty = Buffer::new(&mut fonts, Metrics::new(16.0, CELL_HEIGHT));
        Self {
            fonts,
            empty,
            swash: SwashCache::new(),
            rasters: Vec::new(),
            raster_ids: HashMap::new(),
            shapes: HashMap::new(),
            recent: VecDeque::new(),
            cached_bytes: 0,
        }
    }
}
impl TextResources {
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
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(16.0, CELL_HEIGHT));
        buffer.set_size(None, Some(CELL_HEIGHT));
        buffer.set_wrap(Wrap::None);
        buffer.set_text(
            text,
            &Attrs::new()
                .family(Family::Name("FantasqueSansM Nerd Font Mono"))
                .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
                .style(if italic { Style::Italic } else { Style::Normal }),
            Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(&mut self.fonts, false);
        let mut glyphs: Vec<_> = buffer
            .layout_runs()
            .flat_map(|run| run.glyphs.iter().cloned())
            .collect();
        let mut cluster_left = HashMap::<usize, f32>::new();
        for glyph in &glyphs {
            cluster_left
                .entry(glyph.start)
                .and_modify(|x| *x = x.min(glyph.x))
                .or_insert(glyph.x);
        }
        let mut start = 0;
        while start < glyphs.len() {
            if glyphs[start].level.is_rtl() {
                // Preserve visual ordering and joining advances. Align the
                // complete directional span with the right edge of its cells.
                let level = glyphs[start].level;
                let end = start
                    + glyphs[start..]
                        .iter()
                        .position(|glyph| glyph.level != level)
                        .unwrap_or(glyphs.len() - start);
                let span = &mut glyphs[start..end];
                let byte_end = span.iter().map(|glyph| glyph.end).max().unwrap();
                let anchor = anchors.partition_point(|(byte, _)| *byte < byte_end);
                let target_right = anchors[anchor].1 as f32 * CELL_WIDTH;
                let right = span
                    .iter()
                    .map(|glyph| glyph.x + glyph.w)
                    .reduce(f32::max)
                    .unwrap();
                for glyph in span {
                    glyph.x += target_right - right;
                }
                start = end;
            } else {
                let glyph = &mut glyphs[start];
                let anchor = anchors
                    .partition_point(|(byte, _)| *byte <= glyph.start)
                    .saturating_sub(1);
                glyph.x += anchors[anchor].1 as f32 * CELL_WIDTH - cluster_left[&glyph.start];
                start += 1;
            }
        }
        // Reserve the GPU custom-vector budget before it is populated.
        let bytes = text.len()
            + std::mem::size_of_val(anchors)
            + glyphs.capacity() * std::mem::size_of::<LayoutGlyph>()
            + glyphs.len().next_power_of_two().max(4) * std::mem::size_of::<CustomGlyph>();
        let run = Rc::new(ShapedRun {
            glyphs,
            custom: OnceCell::new(),
        });
        if bytes <= MAX_CACHED_BYTES {
            while self.recent.len() >= MAX_CACHED_RUNS
                || self.cached_bytes + bytes > MAX_CACHED_BYTES
            {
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
    pub fn prepare_custom(&mut self, run: &ShapedRun) -> Result<()> {
        if run.custom.get().is_some() {
            return Ok(());
        }
        let mut custom = Vec::new();
        for glyph in &run.glyphs {
            let physical = glyph.physical((0.0, 16.0), 1.0);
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
                    .map_err(|_| "glyphon custom glyph atlas exhausted")?;
                self.rasters.push(RasterizedCustomGlyph {
                    data: image.data.clone(),
                    content_type: match image.content {
                        SwashContent::Mask => ContentType::Mask,
                        SwashContent::Color => ContentType::Color,
                        SwashContent::SubpixelMask => {
                            return Err("unsupported subpixel raster".into());
                        }
                    },
                });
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
pub type SharedText = Rc<RefCell<TextResources>>;

#[cfg(test)]
#[path = "shaping_tests.rs"]
mod tests;
