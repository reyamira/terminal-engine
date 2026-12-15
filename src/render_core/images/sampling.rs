//! Match Ghostty's sRGBA texture filtering before its fragment shader premultiplies.

pub(super) struct Sampler<'a> {
    pixels: &'a [u8],
    width: usize,
    height: usize,
    channels: usize,
}

#[derive(Clone, Copy)]
pub(super) struct Axis {
    first: usize,
    second: usize,
    weight: f32,
}

impl Axis {
    pub(super) fn new(
        position: i64,
        source: u32,
        extent: u32,
        destination: u32,
        limit: usize,
    ) -> Self {
        // Texture coordinates address texel centers, not their top-left corners.
        let coordinate = (f64::from(source)
            + (position as f64 + 0.5) * f64::from(extent) / f64::from(destination)
            - 0.5)
            .clamp(0.0, (limit - 1) as f64);
        let first = coordinate.floor() as usize;
        Self {
            first,
            second: (first + 1).min(limit - 1),
            weight: (coordinate - first as f64) as f32,
        }
    }
}

impl<'a> Sampler<'a> {
    pub(super) fn new(pixels: &'a [u8], width: u32, height: u32, channels: usize) -> Self {
        Self {
            pixels,
            width: width as usize,
            height: height as usize,
            channels,
        }
    }

    pub(super) fn x(&self, position: i64, source: u32, extent: u32, destination: u32) -> Axis {
        Axis::new(position, source, extent, destination, self.width)
    }

    pub(super) fn y(&self, position: i64, source: u32, extent: u32, destination: u32) -> Axis {
        Axis::new(position, source, extent, destination, self.height)
    }

    pub(super) fn texel_over(&self, x: usize, y: usize, target: &mut [u8]) {
        let offset = (y * self.width + x) * self.channels;
        let alpha = if self.channels == 4 {
            u32::from(self.pixels[offset + 3])
        } else {
            255
        };
        if alpha == 255 {
            target[..3].copy_from_slice(&self.pixels[offset..offset + 3]);
            target[3] = 255;
        } else if alpha != 0 {
            let opacity = alpha as f32 / 255.0;
            for channel in 0..3 {
                let source = fast_srgb8::srgb8_to_f32(self.pixels[offset + channel]);
                let destination = fast_srgb8::srgb8_to_f32(target[channel]);
                target[channel] =
                    fast_srgb8::f32_to_srgb8(source * opacity + destination * (1.0 - opacity));
            }
            target[3] = (alpha + (u32::from(target[3]) * (255 - alpha) + 127) / 255) as u8;
        }
    }

    pub(super) fn over(&self, x: Axis, y: Axis, target: &mut [u8]) {
        let offsets = [
            (y.first * self.width + x.first) * self.channels,
            (y.first * self.width + x.second) * self.channels,
            (y.second * self.width + x.first) * self.channels,
            (y.second * self.width + x.second) * self.channels,
        ];
        let interpolate = |values: [f32; 4]| {
            let top = values[0] + (values[1] - values[0]) * x.weight;
            let bottom = values[2] + (values[3] - values[2]) * x.weight;
            top + (bottom - top) * y.weight
        };
        // Ghostty filters straight alpha independently, including invisible RGB.
        let alpha = if self.channels == 4 {
            interpolate(offsets.map(|offset| f32::from(self.pixels[offset + 3]))) / 255.0
        } else {
            1.0
        };
        if alpha == 0.0 {
            return;
        }
        // tiny-skia filters premultiplied code values and decodes after sampling.
        // Neither operation matches an sRGBA GPU texture, so sample borrowed bytes here.
        for channel in 0..3 {
            let linear = interpolate(
                offsets.map(|offset| fast_srgb8::srgb8_to_f32(self.pixels[offset + channel])),
            );
            let destination = fast_srgb8::srgb8_to_f32(target[channel]);
            target[channel] =
                fast_srgb8::f32_to_srgb8(linear * alpha + destination * (1.0 - alpha));
        }
        target[3] = (255.0 * alpha + f32::from(target[3]) * (1.0 - alpha))
            .round()
            .clamp(0.0, 255.0) as u8;
    }
}
