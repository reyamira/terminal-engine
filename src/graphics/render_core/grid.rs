//! Cell-local geometry shared by the CPU and GPU renderers.
//!
//! Ghostty's maintained sprite port owns the Unicode geometry. This adapter
//! coalesces equal coverage into non-overlapping integer rectangles.

use qwertty_term_sprite::{Glyph, Metrics, Sprite};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

#[derive(Clone, Copy, Debug)]
struct Rectangle {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    coverage: u8,
}

#[derive(Default)]
struct Cache {
    glyphs: HashMap<(u32, [i64; 12]), Rc<[Rectangle]>>,
    bytes: usize,
}

thread_local! {
    // Repeated frames, narrow/wide cells, and renderer instances on this thread
    // share geometry without rasterizing or copying it.
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Emit cell-relative, non-overlapping coverage rectangles for a grid glyph.
///
/// The final callback arguments give underline selection and alpha coverage.
/// The return value is true only when `text` is one supported grid scalar, in
/// which case the caller must not also draw it with a font. Decorations still
/// emit when text is unsupported. Text with combining marks stays with the font.
/// All rectangles lie inside the supplied cell metrics. The sprite library
/// defines the supported terminal codepoints.
pub fn rectangles(
    text: &str,
    underline: &str,
    metrics: &Metrics,
    mut emit: impl FnMut(u32, u32, u32, u32, bool, u8),
) -> bool {
    let mut chars = text.chars();
    let codepoint = chars
        .next()
        .filter(|_| chars.next().is_none())
        .map(u32::from);
    let codepoint = codepoint.filter(|&cp| qwertty_term_sprite::has_codepoint(cp));
    let decoration = match underline {
        "single" => Some(Sprite::Underline),
        "double" => Some(Sprite::UnderlineDouble),
        "curly" => Some(Sprite::UnderlineCurly),
        "dotted" => Some(Sprite::UnderlineDotted),
        "dashed" => Some(Sprite::UnderlineDashed),
        _ => None,
    };
    if metrics.cell_width == 0 || metrics.cell_height == 0 {
        return codepoint.is_some();
    }
    for (cp, is_underline) in [
        (codepoint, false),
        (decoration.map(Sprite::codepoint), true),
    ] {
        let Some(cp) = cp else { continue };
        let rectangles = cached(cp, metrics);
        for rect in rectangles.iter() {
            emit(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                is_underline,
                rect.coverage,
            );
        }
    }
    codepoint.is_some()
}

/// Emit one native-style cursor or decoration sprite through the shared cache.
pub(crate) fn sprite_rectangles(
    sprite: Sprite,
    metrics: &Metrics,
    mut emit: impl FnMut(u32, u32, u32, u32, u8),
) {
    if metrics.cell_width == 0 || metrics.cell_height == 0 {
        return;
    }
    for rectangle in cached(sprite.codepoint(), metrics).iter() {
        emit(
            rectangle.x,
            rectangle.y,
            rectangle.width,
            rectangle.height,
            rectangle.coverage,
        );
    }
}

// The sprite puts half the bar left of the cell. Keep this overhang in
// cached coordinates and restore it at paint time, except at the viewport edge.
pub(super) fn bar_overhang(metrics: &Metrics) -> u32 {
    metrics.cursor_thickness.div_ceil(2)
}

fn cached(codepoint: u32, metrics: &Metrics) -> Rc<[Rectangle]> {
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let (width, height) = (metrics.cell_width, metrics.cell_height);
        let key = (
            codepoint,
            [
                i64::from(width),
                i64::from(height),
                i64::from(metrics.cell_baseline),
                i64::from(metrics.underline_position),
                i64::from(metrics.underline_thickness),
                i64::from(metrics.strikethrough_position),
                i64::from(metrics.strikethrough_thickness),
                i64::from(metrics.overline_position),
                i64::from(metrics.overline_thickness),
                i64::from(metrics.box_thickness),
                i64::from(metrics.cursor_thickness),
                i64::from(metrics.cursor_height),
            ],
        );
        if let Some(rectangles) = cache.glyphs.get(&key) {
            return Rc::clone(rectangles);
        }
        let rectangles: Rc<[Rectangle]> = {
            let mut metrics = *metrics;
            // Double underlines must fit in the library's padded canvas.
            metrics.underline_thickness = metrics.underline_thickness.min((height / 2).max(1));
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
            let bar = cp == Sprite::CursorBar.codepoint();
            if bar {
                // The sprite canvas reserves a quarter-cell of horizontal padding.
                metrics.cell_width = width.max(4 * bar_overhang(&metrics));
            }
            let mut glyph = qwertty_term_sprite::render(cp, &metrics)
                .expect("only supported sprite codepoints reach the geometry cache");
            if bar {
                glyph.offset_x += bar_overhang(&metrics) as i32;
            }
            raster_rectangles(&glyph, width, height).into()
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

fn raster_rectangles(glyph: &Glyph, width: u32, height: u32) -> Vec<Rectangle> {
    // The port's actual offset_y is measured from the cell bottom, even though
    // its Glyph documentation calls that anchor the baseline (Canvas::into_glyph).
    let left = i64::from(glyph.offset_x);
    let top = i64::from(height) - i64::from(glyph.offset_y);
    let x0 = left.max(0) as u32;
    let x1 = (left + i64::from(glyph.width)).clamp(0, i64::from(width)) as u32;
    let y0 = top.max(0) as u32;
    let y1 = (top + i64::from(glyph.height)).clamp(0, i64::from(height)) as u32;
    let mut rectangles: Vec<Rectangle> = Vec::new();
    let mut previous: Vec<(u32, u32, u8, usize)> = Vec::new();
    let mut current = Vec::new();
    for y in y0..y1 {
        let row = (i64::from(y) - top) as usize * glyph.width as usize;
        let coverage = |x: u32| glyph.alpha[row + (i64::from(x) - left) as usize];
        let mut x = x0;
        while x < x1 {
            let alpha = coverage(x);
            if alpha == 0 {
                x += 1;
                continue;
            }
            let start = x;
            while x < x1 && coverage(x) == alpha {
                x += 1;
            }
            let run_width = x - start;
            let index = if let Some(&(_, _, _, index)) = previous
                .iter()
                .find(|&&(px, pw, pa, _)| px == start && pw == run_width && pa == alpha)
            {
                rectangles[index].height += 1;
                index
            } else {
                rectangles.push(Rectangle {
                    x: start,
                    y,
                    width: run_width,
                    height: 1,
                    coverage: alpha,
                });
                rectangles.len() - 1
            };
            current.push((start, run_width, alpha, index));
        }
        std::mem::swap(&mut previous, &mut current);
        current.clear();
    }
    rectangles
}

#[cfg(test)]
#[path = "grid/tests.rs"]
mod tests;
