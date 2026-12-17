#[cfg(any(feature = "native-offscreen", feature = "render-gpu"))]
use crate::ErrorKind;
use crate::{Error, Result, headless};
use std::path::Path;

/// Owned, top-left, tightly packed straight RGBA8 sRGB pixels.
/// Native readback is bottom-left sRGB-encoded premultiplied linear RGBA.
pub struct RgbaImage {
    pixels: Pixels,
}

enum Pixels {
    Cpu(headless::Screenshot),
    #[cfg(any(feature = "native-offscreen", feature = "render-gpu"))]
    Gpu {
        width: u32,
        height: u32,
        data: std::sync::Arc<Vec<u8>>,
    },
}

impl RgbaImage {
    pub(super) fn from_cpu(screenshot: headless::Screenshot) -> Self {
        Self {
            pixels: Pixels::Cpu(screenshot),
        }
    }

    #[cfg(feature = "render-gpu")]
    pub(super) fn from_portable(width: u32, height: u32, data: std::sync::Arc<Vec<u8>>) -> Self {
        Self {
            pixels: Pixels::Gpu {
                width,
                height,
                data,
            },
        }
    }

    pub fn width(&self) -> u32 {
        match &self.pixels {
            Pixels::Cpu(image) => image.width(),
            #[cfg(any(feature = "native-offscreen", feature = "render-gpu"))]
            Pixels::Gpu { width, .. } => *width,
        }
    }

    pub fn height(&self) -> u32 {
        match &self.pixels {
            Pixels::Cpu(image) => image.height(),
            #[cfg(any(feature = "native-offscreen", feature = "render-gpu"))]
            Pixels::Gpu { height, .. } => *height,
        }
    }

    pub fn rgba(&self) -> &[u8] {
        match &self.pixels {
            Pixels::Cpu(image) => image.rgba(),
            #[cfg(any(feature = "native-offscreen", feature = "render-gpu"))]
            Pixels::Gpu { data, .. } => data,
        }
    }

    pub fn png(&self) -> Result<Vec<u8>> {
        match &self.pixels {
            Pixels::Cpu(image) => image.png(),
            #[cfg(any(feature = "native-offscreen", feature = "render-gpu"))]
            Pixels::Gpu {
                width,
                height,
                data,
            } => {
                // tiny-skia's encoder expects premultiplied pixels, unlike rgba().
                let mut pixmap = tiny_skia::Pixmap::new(*width, *height).ok_or_else(|| {
                    Error::new(ErrorKind::LimitExceeded, "cannot allocate PNG pixels")
                })?;
                for (rgba, pixel) in data.chunks_exact(4).zip(pixmap.pixels_mut()) {
                    *pixel = tiny_skia::ColorU8::from_rgba(rgba[0], rgba[1], rgba[2], rgba[3])
                        .premultiply();
                }
                pixmap.encode_png().map_err(Error::data)
            }
        }
    }

    pub fn save_png(&self, path: impl AsRef<Path>) -> Result<()> {
        std::fs::write(path, self.png()?).map_err(Error::from)
    }

    #[cfg(feature = "native-offscreen")]
    pub(super) fn from_gpu(pixels: crate::GpuPixels<'_>, max_pixels: u64) -> Result<Self> {
        let count = u64::from(pixels.width) * u64::from(pixels.height);
        let len = count
            .checked_mul(4)
            .and_then(|len| usize::try_from(len).ok());
        if count > max_pixels || pixels.width == 0 || pixels.height == 0 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "GPU screenshot exceeds pixel limit",
            ));
        }
        let len = len.ok_or_else(|| {
            Error::new(
                ErrorKind::LimitExceeded,
                "GPU screenshot exceeds address space",
            )
        })?;
        if len != pixels.data.len() {
            return Err(Error::data("invalid GPU pixel length"));
        }
        let stride = pixels.width as usize * 4;
        let mut data = Vec::new();
        data.try_reserve_exact(len)?;
        for row in pixels.data.chunks_exact(stride).rev() {
            for rgba in row.chunks_exact(4) {
                let alpha = rgba[3];
                if alpha == 0 {
                    data.extend_from_slice(&[0, 0, 0, 0]);
                } else if alpha == 255 {
                    data.extend_from_slice(rgba);
                } else {
                    // Ghostty multiplies linear RGB before its sRGB target encodes it.
                    // Unpremultiplying encoded bytes brightens transparent screenshots.
                    let alpha = f32::from(alpha) / 255.0;
                    for &channel in &rgba[..3] {
                        data.push(fast_srgb8::f32_to_srgb8(
                            fast_srgb8::srgb8_to_f32(channel) / alpha,
                        ));
                    }
                    data.push(rgba[3]);
                }
            }
        }
        Ok(Self {
            pixels: Pixels::Gpu {
                width: pixels.width,
                height: pixels.height,
                data: std::sync::Arc::new(data),
            },
        })
    }
}
