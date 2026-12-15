//! Cell-local geometry shared by the CPU and GPU renderers.
//!
//! Ghostty's maintained sprite port owns the Unicode geometry. This adapter
//! quantizes its coverage to opaque rectangles because both renderers expose
//! the same integer rectangle primitive, not an alpha-mask primitive.

use qwertty_term_sprite::{Glyph, Metrics, Sprite};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

#[derive(Clone, Copy, Debug)]
struct Rectangle {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Default)]
struct Cache {
    glyphs: HashMap<(u32, u32, u32, u32), Rc<[Rectangle]>>,
    bytes: usize,
}

thread_local! {
    // Repeated frames, narrow/wide cells, and renderer instances on this thread
    // share geometry without rasterizing or copying it.
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Emit cell-relative, non-overlapping rectangles for a grid glyph and underline.
///
/// The final callback argument distinguishes underline color from foreground.
/// The return value is true only when `text` is one supported grid scalar, in
/// which case the caller must not also draw it with a font. Decorations still
/// emit when text is unsupported. Text with combining marks stays with the font.
/// All rectangles lie inside `width` by `height`; `baseline` is measured from
/// the cell top. Supported glyphs are Unicode box drawing, block elements, and
/// the Powerline separators supported by the sprite crate.
pub fn rectangles(
    text: &str,
    underline: &str,
    width: u32,
    height: u32,
    baseline: u32,
    mut emit: impl FnMut(u32, u32, u32, u32, bool),
) -> bool {
    let mut chars = text.chars();
    let codepoint = chars
        .next()
        .filter(|_| chars.next().is_none())
        .map(u32::from);
    let codepoint = codepoint.filter(|&cp| {
        matches!(cp, 0x2500..=0x259f | 0xe0b0..=0xe0d4) && qwertty_term_sprite::has_codepoint(cp)
    });
    let decoration = match underline {
        "single" => Some(Sprite::Underline),
        "double" => Some(Sprite::UnderlineDouble),
        "curly" => Some(Sprite::UnderlineCurly),
        "dotted" => Some(Sprite::UnderlineDotted),
        "dashed" => Some(Sprite::UnderlineDashed),
        _ => None,
    };
    if width == 0 || height == 0 {
        return codepoint.is_some();
    }
    for (cp, is_underline) in [
        (codepoint, false),
        (decoration.map(Sprite::codepoint), true),
    ] {
        let Some(cp) = cp else { continue };
        let rectangles = cached(cp, width, height, baseline.min(height));
        for rect in rectangles.iter() {
            emit(rect.x, rect.y, rect.width, rect.height, is_underline);
        }
    }
    codepoint.is_some()
}

fn cached(codepoint: u32, width: u32, height: u32, baseline: u32) -> Rc<[Rectangle]> {
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let key = (codepoint, width, height, baseline);
        if let Some(rectangles) = cache.glyphs.get(&key) {
            return Rc::clone(rectangles);
        }
        let rectangles: Rc<[Rectangle]> = {
            let mut metrics = Metrics::simple(width, height);
            metrics.cell_baseline = baseline;
            let thickness = metrics.underline_thickness;
            metrics.underline_position = baseline
                .saturating_add(2 * thickness)
                .min(height.saturating_sub(2 * thickness));
            let mut cp = codepoint;
            if height < 3
                && matches!(
                    Sprite::from_codepoint(cp),
                    Some(Sprite::UnderlineDouble | Sprite::UnderlineCurly)
                )
            {
                // Tiny cells cannot contain two separated strokes or a wave.
                cp = Sprite::Underline.codepoint();
            }
            if cp == Sprite::UnderlineCurly.codepoint() {
                let amplitude = (f64::from(width) / std::f64::consts::PI).ceil() as u32;
                metrics.underline_position = metrics
                    .underline_position
                    .min(height.saturating_sub(amplitude.saturating_add(thickness)));
            }
            let glyph = qwertty_term_sprite::render(cp, &metrics)
                .expect("only supported sprite codepoints reach the geometry cache");
            raster_rectangles(&glyph, width, height, codepoint).into()
        };
        // Keep reuse bounded when applications change cell metrics repeatedly.
        const MAX_CACHE_BYTES: usize = 1024 * 1024;
        let bytes = std::mem::size_of_val(rectangles.as_ref()) + 64;
        if bytes <= MAX_CACHE_BYTES {
            if cache.bytes + bytes > MAX_CACHE_BYTES {
                cache.glyphs.clear();
                cache.bytes = 0;
            }
            cache.bytes += bytes;
            cache.glyphs.insert(key, Rc::clone(&rectangles));
        }
        rectangles
    })
}

fn raster_rectangles(glyph: &Glyph, width: u32, height: u32, codepoint: u32) -> Vec<Rectangle> {
    let shade = matches!(codepoint, 0x2591..=0x2593);
    let filled_separator = matches!(
        codepoint,
        0xe0b0 | 0xe0b2 | 0xe0b4 | 0xe0b6 | 0xe0b8 | 0xe0ba | 0xe0bc | 0xe0be | 0xe0d2 | 0xe0d4
    );
    // The port's actual offset_y is measured from the cell bottom, even though
    // its Glyph documentation calls that anchor the baseline (Canvas::into_glyph).
    let left = i64::from(glyph.offset_x);
    let top = i64::from(height) - i64::from(glyph.offset_y);
    let x0 = left.max(0) as u32;
    let x1 = (left + i64::from(glyph.width)).clamp(0, i64::from(width)) as u32;
    let y0 = top.max(0) as u32;
    let y1 = (top + i64::from(glyph.height)).clamp(0, i64::from(height)) as u32;
    let mut rectangles: Vec<Rectangle> = Vec::new();
    let mut previous: Vec<(u32, u32, usize)> = Vec::new();
    let mut current = Vec::new();
    for y in y0..y1 {
        let row = (i64::from(y) - top) as usize * glyph.width as usize;
        let covered = |x: u32| {
            let alpha = glyph.alpha[row + (i64::from(x) - left) as usize];
            if shade {
                // The API has no alpha argument. Ordered 2x2 coverage preserves
                // the three block densities instead of dropping light shades.
                const BAYER: [[u8; 2]; 2] = [[0, 128], [192, 64]];
                alpha > BAYER[(y % 2) as usize][(x % 2) as usize]
            } else {
                // Filled separators must cover their connecting borders.
                // Strokes use nearest coverage so round corners retain the
                // same edge thickness as straight box-drawing neighbors.
                alpha >= 128
                    || (filled_separator
                        && alpha != 0
                        && (x == 0 || x + 1 == width || y == 0 || y + 1 == height))
            }
        };
        let mut x = x0;
        while x < x1 {
            if !covered(x) {
                x += 1;
                continue;
            }
            let start = x;
            while x < x1 && covered(x) {
                x += 1;
            }
            let run_width = x - start;
            let index = if let Some(&(_, _, index)) = previous
                .iter()
                .find(|&&(px, pw, _)| px == start && pw == run_width)
            {
                rectangles[index].height += 1;
                index
            } else {
                rectangles.push(Rectangle {
                    x: start,
                    y,
                    width: run_width,
                    height: 1,
                });
                rectangles.len() - 1
            };
            current.push((start, run_width, index));
        }
        std::mem::swap(&mut previous, &mut current);
        current.clear();
    }
    rectangles
}

#[cfg(test)]
#[path = "grid/tests.rs"]
mod tests;
