//! Host-owned background pixels. Terminal output cannot configure this layer.
use super::RenderOptions;
use crate::{Error, ErrorKind, Result};
use std::sync::Arc;
use tiny_skia::Pixmap;

/// Scaling of a host background image inside the terminal viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackgroundFit {
    /// Preserve aspect ratio and fill the viewport, cropping excess pixels.
    #[default]
    Cover,
    /// Preserve aspect ratio and show the complete image.
    Contain,
    /// Scale each axis independently to fill the viewport.
    Stretch,
    /// Keep one source pixel per output pixel.
    Native,
}

/// Repetition outside the positioned image rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackgroundRepeat {
    #[default]
    None,
    Both,
    Horizontal,
    Vertical,
}

#[derive(Debug)]
struct Pixels {
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
}

/// An immutable, host-supplied, top-left straight RGBA8 sRGB image.
///
/// No file path, URL, terminal escape sequence, or native image identifier is
/// accepted. Decode images in the trusted host and construct this value there.
/// Clones share pixel storage. Changing placement never copies source pixels.
/// The image covers the viewport, not renderer padding. Explicit cell colors
/// and Kitty images retain their normal ordering above this layer.
#[derive(Clone, Debug)]
pub struct BackgroundImage {
    pixels: Arc<Pixels>,
    pub fit: BackgroundFit,
    /// Horizontal and vertical alignment: zero is left/top, one is right/bottom.
    pub position: [f32; 2],
    pub repeat: BackgroundRepeat,
    /// Image opacity, independent of the terminal's default background opacity.
    pub opacity: f32,
}

impl BackgroundImage {
    /// Validate tightly packed RGBA bytes without copying an existing `Arc`.
    pub fn new(width: u32, height: u32, rgba: impl Into<Arc<[u8]>>) -> Result<Self> {
        let rgba = rgba.into();
        let bytes = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|n| n.checked_mul(4));
        if width == 0
            || height == 0
            || bytes.and_then(|n| usize::try_from(n).ok()) != Some(rgba.len())
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "background image dimensions do not match RGBA pixels",
            ));
        }
        Ok(Self {
            pixels: Arc::new(Pixels {
                width,
                height,
                rgba,
            }),
            fit: BackgroundFit::default(),
            position: [0.5, 0.5],
            repeat: BackgroundRepeat::None,
            opacity: 1.0,
        })
    }

    pub fn width(&self) -> u32 {
        self.pixels.width
    }
    pub fn height(&self) -> u32 {
        self.pixels.height
    }
    pub fn rgba(&self) -> &[u8] {
        &self.pixels.rgba
    }

    pub(crate) fn validate(&self, options: &RenderOptions) -> Result<()> {
        if !self.opacity.is_finite()
            || !(0.0..=1.0).contains(&self.opacity)
            || self
                .position
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "background image opacity and position must be finite values from zero to one",
            ));
        }
        options.check_pixels(self.width(), self.height())?;
        options.check_bytes(0, self.rgba().len())
    }

    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pixels, &other.pixels)
            && self.fit == other.fit
            && self.position == other.position
            && self.repeat == other.repeat
            && self.opacity == other.opacity
    }
}

/// Reusable premultiplied-sRGB viewport base shared by CPU and GPU renderers.
#[derive(Default)]
pub(crate) struct BackgroundLayer {
    pub pixels: Option<Pixmap>,
    pub generation: u64,
    image: Option<BackgroundImage>,
    background: u32,
    alpha: u8,
}

impl BackgroundLayer {
    pub(crate) fn update(
        &mut self,
        image: Option<&BackgroundImage>,
        width: u32,
        height: u32,
        background: u32,
        background_opacity: f32,
        options: &RenderOptions,
    ) -> Result<bool> {
        let Some(image) = image else {
            let changed = self.pixels.take().is_some();
            self.image = None;
            if changed {
                self.generation = self.generation.wrapping_add(1);
            }
            return Ok(changed);
        };
        image.validate(options)?;
        options.check_pixels(width, height)?;
        options.check_bytes(
            image.rgba().len(),
            (u64::from(width) * u64::from(height) * 4)
                .try_into()
                .map_err(|_| super::options::limit())?,
        )?;
        let alpha = (background_opacity * 255.0).round() as u8;
        let resized = self
            .pixels
            .as_ref()
            .is_none_or(|p| p.width() != width || p.height() != height);
        if !resized
            && self.image.as_ref().is_some_and(|old| old.same(image))
            && self.background == background
            && self.alpha == alpha
        {
            return Ok(false);
        }
        if resized {
            self.pixels = Some(Pixmap::new(width, height).ok_or_else(super::options::limit)?);
        }
        let target = self.pixels.as_mut().unwrap();
        paint(target, image, background, alpha);
        self.image = Some(image.clone());
        self.background = background;
        self.alpha = alpha;
        self.generation = self.generation.wrapping_add(1);
        Ok(true)
    }
}

fn paint(target: &mut Pixmap, image: &BackgroundImage, background: u32, alpha: u8) {
    let width = target.width() as f64;
    let height = target.height() as f64;
    let iw = f64::from(image.width());
    let ih = f64::from(image.height());
    let scale = match image.fit {
        BackgroundFit::Cover => (width / iw).max(height / ih),
        BackgroundFit::Contain => (width / iw).min(height / ih),
        BackgroundFit::Native | BackgroundFit::Stretch => 1.0,
    };
    let (dw, dh) = if image.fit == BackgroundFit::Stretch {
        (width, height)
    } else {
        (iw * scale, ih * scale)
    };
    let left = (width - dw) * f64::from(image.position[0]);
    let top = (height - dh) * f64::from(image.position[1]);
    let repeat_x = matches!(
        image.repeat,
        BackgroundRepeat::Both | BackgroundRepeat::Horizontal
    );
    let repeat_y = matches!(
        image.repeat,
        BackgroundRepeat::Both | BackgroundRepeat::Vertical
    );
    let base = [
        ((background >> 16) & 255) as f32,
        ((background >> 8) & 255) as f32,
        (background & 255) as f32,
    ];
    let base_alpha = f32::from(alpha) / 255.0;
    for (i, pixel) in target.data_mut().chunks_exact_mut(4).enumerate() {
        let x = (i % width as usize) as f64 + 0.5 - left;
        let y = (i / width as usize) as f64 + 0.5 - top;
        let x = if repeat_x { x.rem_euclid(dw) } else { x };
        let y = if repeat_y { y.rem_euclid(dh) } else { y };
        let sample = if (0.0..dw).contains(&x) && (0.0..dh).contains(&y) {
            sample(image, x / dw * iw - 0.5, y / dh * ih - 0.5)
        } else {
            [0.0; 4]
        };
        let a = sample[3] * image.opacity;
        for c in 0..3 {
            pixel[c] = (sample[c] * image.opacity + base[c] * base_alpha * (1.0 - a))
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        pixel[3] = ((a + base_alpha * (1.0 - a)) * 255.0).round() as u8;
    }
}

// Interpolate premultiplied code values so transparent texels do not add fringes.
fn sample(image: &BackgroundImage, x: f64, y: f64) -> [f32; 4] {
    let x = x.clamp(0.0, f64::from(image.width() - 1));
    let y = y.clamp(0.0, f64::from(image.height() - 1));
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let fx = (x - f64::from(x0)) as f32;
    let fy = (y - f64::from(y0)) as f32;
    let mut result = [0.0; 4];
    for (sy, wy) in [(y0, 1.0 - fy), ((y0 + 1).min(image.height() - 1), fy)] {
        for (sx, wx) in [(x0, 1.0 - fx), ((x0 + 1).min(image.width() - 1), fx)] {
            let offset = (u64::from(sy) * u64::from(image.width()) + u64::from(sx)) as usize * 4;
            let p = &image.rgba()[offset..offset + 4];
            let a = f32::from(p[3]) / 255.0;
            let weight = wx * wy;
            for c in 0..3 {
                result[c] += f32::from(p[c]) * a * weight;
            }
            result[3] += a * weight;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_repeat_retains_pixels_and_transparent_edges() -> Result<()> {
        let mut image = BackgroundImage::new(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 0])?;
        image.fit = BackgroundFit::Native;
        image.position = [0.0, 0.0];
        image.repeat = BackgroundRepeat::Both;
        let options = RenderOptions::default();
        let mut layer = BackgroundLayer::default();
        assert!(layer.update(Some(&image), 4, 1, 0x0000ff, 0.5, &options)?);
        assert_eq!(
            layer.pixels.as_ref().unwrap().data(),
            &[
                255, 0, 0, 255, 0, 0, 128, 128, 255, 0, 0, 255, 0, 0, 128, 128
            ]
        );
        let pointer = layer.pixels.as_ref().unwrap().data().as_ptr();
        assert!(!layer.update(Some(&image), 4, 1, 0x0000ff, 0.5, &options)?);
        assert_eq!(layer.pixels.as_ref().unwrap().data().as_ptr(), pointer);
        image.opacity = 0.0;
        assert!(layer.update(Some(&image), 4, 1, 0x0000ff, 0.5, &options)?);
        assert!(
            layer
                .pixels
                .as_ref()
                .unwrap()
                .data()
                .chunks_exact(4)
                .all(|p| p == [0, 0, 128, 128])
        );
        Ok(())
    }

    #[test]
    fn rejects_overflow_and_invalid_placement_before_painting() -> Result<()> {
        assert!(BackgroundImage::new(u32::MAX, u32::MAX, Vec::new()).is_err());
        let mut image = BackgroundImage::new(1, 1, vec![255; 4])?;
        image.position[0] = f32::NAN;
        let mut layer = BackgroundLayer::default();
        assert!(
            layer
                .update(Some(&image), 1, 1, 0, 1.0, &RenderOptions::default())
                .is_err()
        );
        assert!(layer.pixels.is_none());
        Ok(())
    }
}
