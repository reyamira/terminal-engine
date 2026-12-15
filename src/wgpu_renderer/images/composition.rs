use super::{ImagePlacement, RenderOptions};

/// Sorted dirty rows become contiguous pixel spans without temporary storage.
#[derive(Clone)]
pub(super) struct DamageSpans<'a> {
    rows: &'a [usize],
    cell_height: u32,
    padding: u32,
}

impl<'a> DamageSpans<'a> {
    pub(super) fn new(rows: &'a [usize], cell_height: u32, padding: u32) -> Self {
        Self {
            rows,
            cell_height,
            padding,
        }
    }
}

impl Iterator for DamageSpans<'_> {
    type Item = (u32, u32);

    fn next(&mut self) -> Option<Self::Item> {
        let (&first, rest) = self.rows.split_first()?;
        let mut end = first + 1;
        let count = rest
            .iter()
            .take_while(|&&row| {
                if row <= end {
                    end = end.max(row + 1);
                    true
                } else {
                    false
                }
            })
            .count();
        self.rows = &rest[count..];
        Some((
            self.padding + first as u32 * self.cell_height,
            self.padding + end as u32 * self.cell_height,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl Rect {
    pub(super) fn placement(
        placement: &ImagePlacement,
        options: &RenderOptions,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        if placement.source_width == 0 || placement.source_height == 0 {
            return None;
        }
        let padding = i64::from(options.padding);
        let left = i64::from(placement.column) * i64::from(options.cell_width)
            + i64::from(placement.offset_x)
            + padding;
        let top = i64::from(placement.row) * i64::from(options.cell_height)
            + i64::from(placement.offset_y)
            + padding;
        let rect = Self {
            x0: left.clamp(padding, i64::from(width) - padding) as u32,
            y0: top.clamp(padding, i64::from(height) - padding) as u32,
            x1: (left + i64::from(placement.width)).clamp(padding, i64::from(width) - padding)
                as u32,
            y1: (top + i64::from(placement.height)).clamp(padding, i64::from(height) - padding)
                as u32,
        };
        (rect.x0 < rect.x1 && rect.y0 < rect.y1).then_some(rect)
    }

    pub(super) fn clip_y(self, (y0, y1): (u32, u32)) -> Option<Self> {
        let rect = Self {
            y0: self.y0.max(y0),
            y1: self.y1.min(y1),
            ..self
        };
        (rect.y0 < rect.y1).then_some(rect)
    }

    fn overlaps(self, other: Self) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }

    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }
}

pub(super) struct Draw {
    pub index: usize,
    pub rect: Rect,
    pub opaque: bool,
}

/// Keep painter order. Only a later destination read can require a pass boundary.
pub(super) fn batch_end(draws: &[Draw], start: usize) -> usize {
    let mut bounds = draws[start].rect;
    for end in start + 1..draws.len() {
        let draw = &draws[end];
        if !draw.opaque
            && bounds.overlaps(draw.rect)
            && draws[start..end]
                .iter()
                .any(|prior| prior.rect.overlaps(draw.rect))
        {
            return end;
        }
        bounds = bounds.union(draw.rect);
    }
    draws.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_spans_merge_neighbors_but_preserve_clean_rows() {
        assert_eq!(
            DamageSpans::new(&[0, 1, 2, 4, 6, 7], 4, 2).collect::<Vec<_>>(),
            [(2, 14), (18, 22), (26, 34)],
        );
        assert!(DamageSpans::new(&[], 4, 2).next().is_none());
        let rect = Rect {
            x0: 2,
            y0: 3,
            x1: 6,
            y1: 17,
        };
        assert_eq!(
            rect.clip_y((6, 14)),
            Some(Rect {
                y0: 6,
                y1: 14,
                ..rect
            })
        );
        assert_eq!(rect.clip_y((17, 21)), None);
    }

    #[test]
    fn batches_preserve_destination_reads_and_painter_order() {
        let spans = DamageSpans::new(&[0, 1, 3, 5, 6, 7], 1, 0);
        for seed in 0..128u32 {
            let mut random = seed;
            let mut next = || {
                random = random.wrapping_mul(1664525).wrapping_add(1013904223);
                random >> 16
            };
            let draws: Vec<_> = (0..12)
                .map(|index| {
                    let x0 = next() % 8;
                    let y0 = next() % 8;
                    Draw {
                        index,
                        rect: Rect {
                            x0,
                            y0,
                            x1: (x0 + next() % 4 + 1).min(8),
                            y1: (y0 + next() % 4 + 1).min(8),
                        },
                        opaque: next() % 3 == 0,
                    }
                })
                .collect();
            let paint = |pixels: &mut [u32; 64], previous: &[u32; 64], draw: &Draw| {
                for rect in spans.clone().filter_map(|span| draw.rect.clip_y(span)) {
                    for y in rect.y0..rect.y1 {
                        for x in rect.x0..rect.x1 {
                            let pixel = (y * 8 + x) as usize;
                            let color = (draw.index + 1) as u32 * 10;
                            pixels[pixel] = if draw.opaque {
                                color
                            } else {
                                (color + previous[pixel]) / 2
                            };
                        }
                    }
                }
            };
            let mut reference = [7; 64];
            for draw in &draws {
                let previous = reference;
                paint(&mut reference, &previous, draw);
            }
            let mut batched = [7; 64];
            let mut start = 0;
            while start < draws.len() {
                let end = batch_end(&draws, start);
                let previous = batched;
                for draw in &draws[start..end] {
                    paint(&mut batched, &previous, draw);
                }
                start = end;
            }
            assert_eq!(batched, reference, "seed {seed}");
        }
    }
}
