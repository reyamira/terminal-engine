use super::Typography;
use cosmic_text::{CacheKey, CacheKeyFlags, FontSystem, SwashCache, SwashImage};
#[cfg(feature = "render-cpu")]
use cosmic_text::{Color, SwashContent};
use std::ops::{Deref, DerefMut};
use swash::{
    scale::{Render, ScaleContext, Source, StrikeWith},
    zeno::{Angle, Format, Transform, Vector},
};

/// Cosmic's raster cache with Swash's outline thickening and source preference.
pub(crate) struct TextRasterizer {
    cache: SwashCache,
    context: ScaleContext,
    thickening: f32,
}

impl TextRasterizer {
    pub fn new(options: &Typography) -> Self {
        Self {
            cache: SwashCache::new(),
            context: ScaleContext::new(),
            thickening: options.thickening,
        }
    }

    pub fn get_image_uncached(
        &mut self,
        fonts: &mut FontSystem,
        key: CacheKey,
    ) -> Option<SwashImage> {
        if self.thickening == 0.0 {
            return self.cache.get_image_uncached(fonts, key);
        }
        let font = fonts.get_font(key.font_id, key.font_weight)?;
        let face = font.as_swash();
        let mut builder = self
            .context
            .builder(face)
            .size(f32::from_bits(key.font_size_bits))
            .hint(!key.flags.contains(CacheKeyFlags::DISABLE_HINTING));
        if let Some(axis) = face.variations().find_by_tag(u32::from_be_bytes(*b"wght")) {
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
            .embolden(self.thickening)
            .transform(
                key.flags
                    .contains(CacheKeyFlags::FAKE_ITALIC)
                    .then(|| Transform::skew(Angle::from_degrees(14.0), Angle::from_degrees(0.0))),
            )
            .render(&mut scaler, key.glyph_id)
    }

    #[cfg(feature = "render-cpu")]
    pub fn with_pixels(
        &mut self,
        fonts: &mut FontSystem,
        key: CacheKey,
        base: Color,
        mut f: impl FnMut(i32, i32, Color, bool),
    ) {
        if !self.cache.image_cache.contains_key(&key) {
            let image = self.get_image_uncached(fonts, key);
            self.cache.image_cache.insert(key, image);
        }
        let mask = self
            .cache
            .image_cache
            .get(&key)
            .and_then(Option::as_ref)
            .is_some_and(|image| image.content == SwashContent::Mask);
        self.cache
            .with_pixels(fonts, key, base, |x, y, color| f(x, y, color, mask));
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
