//! Match Ghostty's sRGBA texture filtering before its fragment shader premultiplies.

pub(super) struct Sampler<'a> {
    pixels: &'a [u8],
    width: usize,
    height: usize,
    channels: usize,
    code_target: bool,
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
            code_target: false,
        }
    }

    pub(super) fn with_code_target(mut self, enabled: bool) -> Self {
        self.code_target = enabled;
        self
    }

    pub(super) fn x(&self, position: i64, source: u32, extent: u32, destination: u32) -> Axis {
        Axis::new(position, source, extent, destination, self.width)
    }

    pub(super) fn y(&self, position: i64, source: u32, extent: u32, destination: u32) -> Axis {
        Axis::new(position, source, extent, destination, self.height)
    }

    pub(super) fn texel_row(&self, x: i64, y: usize, target: &mut [u8]) {
        let count = target.len() / 4;
        if x >= 0 && (x as usize).saturating_add(count) <= self.width {
            let offset = (y * self.width + x as usize) * self.channels;
            let source = &self.pixels[offset..offset + count * self.channels];
            if self.channels == 3 {
                for (source, target) in source.chunks_exact(3).zip(target.chunks_exact_mut(4)) {
                    target[..3].copy_from_slice(source);
                    target[3] = 255;
                }
                return;
            }
            if source.chunks_exact(4).all(|pixel| pixel[3] == 255) {
                target.copy_from_slice(source);
                return;
            }
        }
        for (position, target) in target.chunks_exact_mut(4).enumerate() {
            let sx = (x + position as i64).clamp(0, self.width as i64 - 1);
            self.texel_over(sx as usize, y, target);
        }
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
        } else if alpha != 0 && self.code_target && target[3] != 255 {
            blend_code(
                self.pixels[offset..offset + 3].try_into().unwrap(),
                alpha as f32 / 255.0,
                target,
            );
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

    #[cfg(test)]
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
        if self.code_target && target[3] != 255 {
            let linear = std::array::from_fn(|channel| {
                interpolate(
                    offsets.map(|offset| fast_srgb8::srgb8_to_f32(self.pixels[offset + channel])),
                )
            });
            blend_linear_code(linear, alpha, target);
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

/// Horizontal filtering is independent of the destination row. Retain the two
/// sampled rows while upscaling, without decoding a full source image.
pub(super) struct Rows {
    columns: Vec<Column>,
    top: Option<usize>,
    bottom: Option<usize>,
}

struct Column {
    axis: Axis,
    top: [f32; 4],
    bottom: [f32; 4],
}

impl Rows {
    pub(super) fn new(
        sampler: &Sampler<'_>,
        start: i64,
        count: usize,
        source: u32,
        extent: u32,
        destination: u32,
    ) -> Self {
        Self {
            columns: (0..count)
                .map(|x| Column {
                    axis: sampler.x(start + x as i64, source, extent, destination),
                    top: [0.0; 4],
                    bottom: [0.0; 4],
                })
                .collect(),
            top: None,
            bottom: None,
        }
    }

    pub(super) fn over(&mut self, sampler: &Sampler<'_>, y: Axis, target: &mut [u8]) {
        if self.top != Some(y.first) && self.bottom == Some(y.first) {
            for column in &mut self.columns {
                std::mem::swap(&mut column.top, &mut column.bottom);
            }
            std::mem::swap(&mut self.top, &mut self.bottom);
        }
        let load_top = self.top != Some(y.first);
        let load_bottom = y.first != y.second && self.bottom != Some(y.second);
        for (column, target) in self.columns.iter_mut().zip(target.chunks_exact_mut(4)) {
            let horizontal = |row: usize| {
                let first = (row * sampler.width + column.axis.first) * sampler.channels;
                let second = (row * sampler.width + column.axis.second) * sampler.channels;
                std::array::from_fn(|channel| {
                    if channel == 3 && sampler.channels == 3 {
                        return 255.0;
                    }
                    let decode = |offset| {
                        let value = sampler.pixels[offset + channel];
                        if channel == 3 {
                            f32::from(value)
                        } else {
                            fast_srgb8::srgb8_to_f32(value)
                        }
                    };
                    let a = decode(first);
                    a + (decode(second) - a) * column.axis.weight
                })
            };
            if load_top {
                column.top = horizontal(y.first);
            }
            if load_bottom {
                column.bottom = horizontal(y.second);
            }
            let bottom = if y.first == y.second {
                column.top
            } else {
                column.bottom
            };
            let sample: [f32; 4] = std::array::from_fn(|channel| {
                column.top[channel] + (bottom[channel] - column.top[channel]) * y.weight
            });
            let alpha = sample[3] / 255.0;
            if alpha == 0.0 {
                continue;
            }
            if sampler.code_target && target[3] != 255 {
                blend_linear_code([sample[0], sample[1], sample[2]], alpha, target);
                continue;
            }
            if alpha == 1.0 {
                for channel in 0..3 {
                    target[channel] = fast_srgb8::f32_to_srgb8(sample[channel]);
                }
                target[3] = 255;
                continue;
            }
            for channel in 0..3 {
                let destination = fast_srgb8::srgb8_to_f32(target[channel]);
                target[channel] =
                    fast_srgb8::f32_to_srgb8(sample[channel] * alpha + destination * (1.0 - alpha));
            }
            target[3] = (255.0 * alpha + f32::from(target[3]) * (1.0 - alpha))
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        self.top = Some(y.first);
        if y.first != y.second {
            self.bottom = Some(y.second);
        }
    }
}

pub(super) fn blend_code(source: [u8; 3], alpha: f32, target: &mut [u8]) {
    blend_linear_code(source.map(fast_srgb8::srgb8_to_f32), alpha, target);
}

fn blend_linear_code(source: [f32; 3], alpha: f32, target: &mut [u8]) {
    let destination_alpha = f32::from(target[3]) / 255.0;
    let output_alpha = alpha + destination_alpha * (1.0 - alpha);
    if output_alpha == 0.0 {
        return;
    }
    for channel in 0..3 {
        let straight = if target[3] == 0 {
            0.0
        } else {
            f32::from(target[channel]) / (255.0 * destination_alpha)
        };
        let destination = if straight <= 0.04045 {
            straight / 12.92
        } else {
            ((straight + 0.055) / 1.055).powf(2.4)
        };
        let linear = (source[channel] * alpha + destination * destination_alpha * (1.0 - alpha))
            / output_alpha;
        let encoded = if linear <= 0.0031308 {
            linear * 12.92
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        target[channel] = (encoded * 255.0 * output_alpha).round().clamp(0.0, 255.0) as u8;
    }
    target[3] = (255.0 * output_alpha).round() as u8;
}
