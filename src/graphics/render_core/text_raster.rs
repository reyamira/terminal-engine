use super::RenderOptions;
use cosmic_text::{CacheKey, CacheKeyFlags, FontSystem, SwashCache, SwashImage};
#[cfg(feature = "render-cpu")]
use cosmic_text::{Color, SwashContent};
#[cfg(feature = "render-cpu")]
use std::collections::VecDeque;
use std::ops::{Deref, DerefMut};

#[cfg(feature = "render-cpu")]
const MAX_CACHED_IMAGES: usize = 8192;
#[cfg(feature = "render-cpu")]
const MAX_CACHED_BYTES: usize = 8 * 1024 * 1024;
use swash::{
    scale::{Render, ScaleContext, Source, StrikeWith},
    zeno::{Angle, Format, Transform, Vector},
};

/// Cosmic's raster cache with Swash's outline thickening and source preference.
pub(crate) struct TextRasterizer {
    cache: SwashCache,
    context: ScaleContext,
    thickening: f32,
    #[cfg(feature = "render-cpu")]
    recent: VecDeque<CacheKey>,
    #[cfg(feature = "render-cpu")]
    cached_bytes: usize,
    #[cfg(feature = "render-cpu")]
    max_cached_bytes: usize,
}

impl TextRasterizer {
    pub fn new(options: &RenderOptions) -> Self {
        Self {
            cache: SwashCache::new(),
            context: ScaleContext::new(),
            thickening: options.typography.thickening,
            #[cfg(feature = "render-cpu")]
            recent: VecDeque::new(),
            #[cfg(feature = "render-cpu")]
            cached_bytes: 0,
            #[cfg(feature = "render-cpu")]
            max_cached_bytes: options.max_svg_bytes.min(MAX_CACHED_BYTES),
        }
    }

    pub fn get_image_uncached(
        &mut self,
        fonts: &mut FontSystem,
        key: CacheKey,
    ) -> Option<SwashImage> {
        let needs_bold = key.font_weight.0 >= 600
            && fonts
                .db()
                .face(key.font_id)
                .is_some_and(|face| face.weight.0 < 600);
        if self.thickening == 0.0 && !needs_bold {
            return self.cache.get_image_uncached(fonts, key);
        }
        let font = fonts.get_font(key.font_id, key.font_weight)?;
        let face = font.as_swash();
        let weight_axis = face.variations().find_by_tag(u32::from_be_bytes(*b"wght"));
        // Variable fonts supply their own weight; color sources ignore emboldening.
        let thickening = self.thickening
            + if needs_bold && weight_axis.is_none() {
                f32::from_bits(key.font_size_bits) / 24.0
            } else {
                0.0
            };
        let mut builder = self
            .context
            .builder(face)
            .size(f32::from_bits(key.font_size_bits))
            .hint(!key.flags.contains(CacheKeyFlags::DISABLE_HINTING));
        if let Some(axis) = weight_axis {
            builder = builder.normalized_coords(face.variations().normalized_coords([(
                u32::from_be_bytes(*b"wght"),
                f32::from(key.font_weight.0).clamp(axis.min_value(), axis.max_value()),
            )]));
        }
        let mut scaler = builder.build();
        let sources = [
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ];
        let mut offset = Vector::new(key.x_bin.as_float(), key.y_bin.as_float());
        if key.flags.contains(CacheKeyFlags::PIXEL_FONT) {
            offset.x = offset.x.round();
            offset.y = offset.y.round();
        }
        Render::new(&sources)
            .format(Format::Alpha)
            .offset(offset)
            .embolden(thickening)
            .transform(
                key.flags
                    .contains(CacheKeyFlags::FAKE_ITALIC)
                    .then(|| Transform::skew(Angle::from_degrees(14.0), Angle::from_degrees(0.0))),
            )
            .render(&mut scaler, key.glyph_id)
    }

    /// An oversized raster lives only through its current pixel walk.
    #[cfg(feature = "render-cpu")]
    fn cache_image(&mut self, key: CacheKey, image: Option<SwashImage>) -> bool {
        let bytes = image.as_ref().map_or(0, |image| image.data.capacity());
        let retained = bytes <= self.max_cached_bytes;
        if retained {
            while self.recent.len() >= MAX_CACHED_IMAGES
                || self.cached_bytes + bytes > self.max_cached_bytes
            {
                let oldest = self.recent.pop_front().unwrap();
                if let Some(Some(image)) = self.cache.image_cache.remove(&oldest) {
                    self.cached_bytes -= image.data.capacity();
                }
            }
            self.cached_bytes += bytes;
            self.recent.push_back(key);
        }
        self.cache.image_cache.insert(key, image);
        retained
    }

    #[cfg(feature = "render-cpu")]
    pub fn with_pixels(
        &mut self,
        fonts: &mut FontSystem,
        key: CacheKey,
        base: Color,
        mut f: impl FnMut(i32, i32, Color, bool),
    ) {
        let transient = if self.cache.image_cache.contains_key(&key) {
            false
        } else {
            let image = self.get_image_uncached(fonts, key);
            !self.cache_image(key, image)
        };
        let mask = self
            .cache
            .image_cache
            .get(&key)
            .and_then(Option::as_ref)
            .is_some_and(|image| image.content == SwashContent::Mask);
        self.cache
            .with_pixels(fonts, key, base, |x, y, color| f(x, y, color, mask));
        if transient {
            self.cache.image_cache.remove(&key);
        }
    }
}

// Glyphon takes Cosmic's cache even when all visible glyphs use custom rasters.
impl Deref for TextRasterizer {
    type Target = SwashCache;
    fn deref(&self) -> &Self::Target {
        &self.cache
    }
}

impl DerefMut for TextRasterizer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.cache
    }
}

#[cfg(all(test, feature = "render-cpu"))]
mod tests {
    use super::*;
    use cosmic_text::{CacheKeyFlags, Weight, fontdb};

    fn key(glyph: u16) -> CacheKey {
        CacheKey::new(
            fontdb::ID::dummy(),
            glyph,
            16.0,
            (0.0, 0.0),
            Weight::NORMAL,
            CacheKeyFlags::empty(),
        )
        .0
    }

    fn image(value: u8) -> SwashImage {
        let mut image = SwashImage::new();
        image.placement.width = 1;
        image.placement.height = 1;
        image.data = vec![value];
        image
    }

    #[test]
    fn cpu_raster_eviction_preserves_live_pixels_and_bounds_missing_glyphs() {
        let mut raster = TextRasterizer::new(&RenderOptions::default());
        raster.max_cached_bytes = 2;
        assert!(raster.cache_image(key(1), Some(image(32))));
        assert!(raster.cache_image(key(2), Some(image(64))));
        assert!(raster.cache_image(key(3), Some(image(128))));
        assert!(!raster.cache.image_cache.contains_key(&key(1)));
        let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), fontdb::Database::new());
        let mut pixels = Vec::new();
        raster.with_pixels(
            &mut fonts,
            key(2),
            Color::rgb(1, 2, 3),
            |x, y, color, mask| {
                pixels.push((x, y, color, mask));
            },
        );
        assert_eq!(pixels, [(0, 0, Color::rgba(1, 2, 3, 64), true)]);
        for glyph in 4..MAX_CACHED_IMAGES as u16 + 8 {
            assert!(raster.cache_image(key(glyph), None));
        }
        assert_eq!(raster.cache.image_cache.len(), MAX_CACHED_IMAGES);
        assert_eq!(raster.cached_bytes, 0);
        raster.with_pixels(&mut fonts, key(4), Color::rgb(0, 0, 0), |_, _, _, _| {
            panic!("a fontless glyph produced pixels");
        });
    }
}
