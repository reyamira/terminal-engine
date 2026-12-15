use super::{COLUMNS, ROWS, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::fmt::Write;
use terminal_engine::ImagePlacement;

pub(super) const CASES: [&str; 4] = [
    "repeated_overlap",
    "sparse_reuse",
    "movement",
    "replacement_upload",
];
pub(super) struct Fixture {
    pub size: (u32, u32),
    pixels: [Vec<u8>; 2],
    uploads: [String; 2],
}
impl Fixture {
    pub fn new(size: (u32, u32)) -> Self {
        let pixels = std::array::from_fn(|variant| {
            let mut data = Vec::with_capacity(size.0 as usize * size.1 as usize * 4);
            for y in 0..size.1 {
                for x in 0..size.0 {
                    data.extend_from_slice(&[
                        (x * 220 / (size.0 - 1) + variant as u32 * 47) as u8,
                        (y * 210 / (size.1 - 1) + variant as u32 * 83) as u8,
                        (40 + ((x / 64) ^ (y / 64)) % 4 * 50) as u8,
                        if (x / 128 + y / 128) % 3 == 0 {
                            128
                        } else {
                            255
                        },
                    ]);
                }
            }
            data
        });
        let uploads = std::array::from_fn(|i| upload(&pixels[i], size, 1));
        Self {
            size,
            pixels,
            uploads,
        }
    }
    pub fn setup(&self, case: &str) -> String {
        let mut input = String::from("\x1b_Ga=d,d=A,q=2\x1b\\\x1b[0m\x1b[2J\x1b[H\x1b[?25l");
        input.push_str(&self.uploads[0]);
        input.push_str(&upload(&self.pixels[1], self.size, 2));
        input.push_str(&self.update(
            if case == "sparse_reuse" {
                "repeated_overlap"
            } else {
                case
            },
            0,
        ));
        input
    }
    pub fn update(&self, case: &str, variant: usize) -> String {
        let mut input = String::new();
        if case != "sparse_reuse" {
            input.push_str("\x1b_Ga=d,d=a,q=2\x1b\\");
        }
        if case == "replacement_upload" {
            input.push_str("\x1b_Ga=d,d=I,i=1,q=2\x1b\\");
            input.push_str(&self.uploads[variant]);
        }
        if case == "repeated_overlap" {
            for index in 0..12 {
                place(
                    &mut input,
                    index % 2 + 1,
                    index + 1,
                    2 + index % 4 * 14 + variant as u32,
                    2 + index / 4 * 6,
                    30,
                    10,
                    index + 1,
                );
            }
        } else if case != "sparse_reuse" {
            let shift = if case == "movement" {
                variant as u32 * 8
            } else {
                0
            };
            place(&mut input, 1, 1, 3 + shift, 3, 60, 20, 1);
        }
        // This cell never intersects an image. It proves sparse frames change.
        let marker = if variant == 0 {
            [45, 91, 219]
        } else {
            [219, 91, 45]
        };
        write!(
            input,
            "\x1b[{ROWS};{COLUMNS}H\x1b[48;2;{};{};{}m \x1b[0m\x1b[H",
            marker[0], marker[1], marker[2]
        )
        .unwrap();
        input
    }
    pub fn verify(
        &self,
        rgba: &[u8],
        dimensions: (u32, u32),
        cell: (u32, u32),
        placements: &[ImagePlacement],
        case: &str,
        variant: usize,
    ) -> Result<f64> {
        let count = if case == "repeated_overlap" || case == "sparse_reuse" {
            12
        } else {
            1
        };
        if placements.len() != count || placements.iter().any(|p| p.layer != "above_text") {
            return Err(format!(
                "{case}: expected {count} above-text placements, got {placements:?}"
            )
            .into());
        }
        for p in placements {
            let index = p
                .placement_id
                .checked_sub(1)
                .ok_or("missing placement ID")?;
            let (column, row, image) = if count == 12 {
                (
                    1 + index % 4 * 14
                        + if case == "repeated_overlap" {
                            variant as u32
                        } else {
                            0
                        },
                    1 + index / 4 * 6,
                    index % 2 + 1,
                )
            } else {
                (
                    2 + if case == "movement" {
                        variant as u32 * 8
                    } else {
                        0
                    },
                    2,
                    1,
                )
            };
            if p.column != column as i32 || p.row != row as i32 || p.image_id != image {
                return Err(format!("{case}: incorrect image placement: {p:?}").into());
            }
        }
        let marker = if variant == 0 {
            [45u8, 91, 219]
        } else {
            [219, 91, 45]
        };
        let offset = (((ROWS - 1) * cell.1 + cell.1 / 2) * dimensions.0
            + (COLUMNS - 1) * cell.0
            + cell.0 / 2) as usize
            * 4;
        if rgba[offset..offset + 3]
            .iter()
            .zip(marker)
            .any(|(a, b)| a.abs_diff(b) > 1)
        {
            return Err(format!("{case}: stale marker").into());
        }
        let mut order: Vec<_> = placements.iter().collect();
        order.sort_by_key(|p| (p.z, p.image_id));
        let mut error = 0.0;
        let mut samples = 0;
        let mut maximum: f64 = 0.0;
        // Independent source-to-screen samples cover transparent pixels, overlaps,
        // image edges and uncovered background. No render code is reused here.
        for y in (7..dimensions.1 - cell.1).step_by(19) {
            for x in (7..dimensions.0).step_by(17) {
                let mut expected = [16.0 / 255.0, 24.0 / 255.0, 39.0 / 255.0].map(decode);
                let mut covered = false;
                for p in &order {
                    let left = i64::from(p.column) * i64::from(cell.0) + i64::from(p.offset_x);
                    let top = i64::from(p.row) * i64::from(cell.1) + i64::from(p.offset_y);
                    let dx = i64::from(x) - left;
                    let dy = i64::from(y) - top;
                    if dx < 0 || dy < 0 || dx >= i64::from(p.width) || dy >= i64::from(p.height) {
                        continue;
                    }
                    covered = true;
                    let source_variant = if p.image_id == 2 {
                        1
                    } else if case == "replacement_upload" {
                        variant
                    } else {
                        0
                    };
                    let source = self.sample(
                        source_variant,
                        f64::from(p.source_x)
                            + (dx as f64 + 0.5) * f64::from(p.source_width) / f64::from(p.width)
                            - 0.5,
                        f64::from(p.source_y)
                            + (dy as f64 + 0.5) * f64::from(p.source_height) / f64::from(p.height)
                            - 0.5,
                    );
                    for c in 0..3 {
                        expected[c] = source[c] * source[3] + expected[c] * (1.0 - source[3]);
                    }
                }
                if !covered {
                    continue;
                }
                let actual = &rgba[((y * dimensions.0 + x) * 4) as usize..][..4];
                if actual[3] != 255 {
                    return Err("image output is not opaque over opaque background".into());
                }
                for c in 0..3 {
                    let difference = (f64::from(actual[c]) - encode(expected[c]) * 255.0).abs();
                    error += difference;
                    maximum = maximum.max(difference);
                }
                samples += 1;
            }
        }
        if samples < 100 {
            return Err("too few image validation samples".into());
        }
        let mae = error / (samples * 3) as f64;
        if mae > 3.0 || maximum > 20.0 {
            return Err(format!(
                "{case}: image reference mismatch: RGB MAE={mae:.3}, max={maximum:.3}"
            )
            .into());
        }
        Ok(mae)
    }
    fn sample(&self, variant: usize, x: f64, y: f64) -> [f64; 4] {
        let x = x.clamp(0.0, f64::from(self.size.0 - 1));
        let y = y.clamp(0.0, f64::from(self.size.1 - 1));
        let mut value = [0.0; 4];
        for (sy, wy) in [
            (y.floor() as u32, 1.0 - y.fract()),
            ((y.floor() as u32 + 1).min(self.size.1 - 1), y.fract()),
        ] {
            for (sx, wx) in [
                (x.floor() as u32, 1.0 - x.fract()),
                ((x.floor() as u32 + 1).min(self.size.0 - 1), x.fract()),
            ] {
                let pixel = &self.pixels[variant][((sy * self.size.0 + sx) * 4) as usize..][..4];
                for c in 0..4 {
                    let code = f64::from(pixel[c]) / 255.0;
                    value[c] += if c < 3 { decode(code) } else { code } * wx * wy;
                }
            }
        }
        value
    }
}
fn decode(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}
fn encode(v: f64) -> f64 {
    if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}
fn place(
    input: &mut String,
    image: u32,
    id: u32,
    column: u32,
    row: u32,
    columns: u32,
    rows: u32,
    z: u32,
) {
    write!(
        input,
        "\x1b[{row};{column}H\x1b_Ga=p,i={image},p={id},q=2,C=1,c={columns},r={rows},z={z}\x1b\\"
    )
    .unwrap();
}
fn upload(pixels: &[u8], size: (u32, u32), image: u32) -> String {
    let encoded = STANDARD.encode(pixels);
    let mut input = String::with_capacity(encoded.len() + encoded.len() / 4096 * 40);
    let chunks = encoded.as_bytes().chunks(4096);
    let count = chunks.len();
    for (index, chunk) in chunks.enumerate() {
        if index == 0 {
            write!(
                input,
                "\x1b_Ga=t,f=32,s={},v={},i={image},q=2,m={};",
                size.0,
                size.1,
                u8::from(count > 1)
            )
            .unwrap();
        } else {
            write!(input, "\x1b_Gm={};", u8::from(index + 1 < count)).unwrap();
        }
        input.push_str(std::str::from_utf8(chunk).unwrap());
        input.push_str("\x1b\\");
    }
    input
}
