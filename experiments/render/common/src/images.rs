//! Native Kitty pixels, composited without decoding or copying image resources.
use crate::Result;
use terminal_engine::{Frame, ImagePlacement, ImageResource, SessionId, View};
use tiny_skia::{Color, Pixmap};

const SELECTION_BACKGROUND: u32 = 0x364f73;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Background {
    column: u32,
    row: u32,
    columns: u32,
    color: u32,
}

/// Premultiplied, full-viewport layers shared by the experimental renderers.
#[derive(Default)]
pub struct Layers {
    pub under: Option<Pixmap>,
    pub over: Option<Pixmap>,
    binding: Option<SessionId>,
    revision: Option<u64>,
    cell_size: (u32, u32),
    size: (u32, u32),
    background: u32,
    screen: u64,
    storage: u64,
    placements_generation: u64,
    placements: Vec<ImagePlacement>,
    order: Vec<usize>,
    backgrounds: Vec<Background>,
    scratch: Vec<Background>,
}

impl Layers {
    /// Capture before text rendering, then replace its background pass with `under`.
    /// Blend `over` after text. Unchanged layers retain their allocations and pixels.
    pub fn update(&mut self, view: &mut View, cell_width: u32, cell_height: u32) -> Result<bool> {
        let binding = view.id();
        let frame = view.frame()?;
        if cell_width == 0 || cell_height == 0 {
            return Err("image layer cell dimensions must be nonzero".into());
        }
        let size = (
            frame
                .columns
                .checked_mul(cell_width)
                .ok_or("image layer width overflow")?,
            frame
                .rows
                .checked_mul(cell_height)
                .ok_or("image layer height overflow")?,
        );
        let same_view = self.binding == Some(binding);
        if same_view
            && self.revision == Some(frame.revision)
            && self.cell_size == (cell_width, cell_height)
            && self.size == size
            && self.storage == frame.image_storage_generation
            && self.screen == frame.image_screen
            && self.placements_generation == frame.image_placements_generation
        {
            return Ok(false);
        }
        let revision = frame.revision;
        if frame.placements.is_empty() {
            let changed = self.under.take().is_some() | self.over.take().is_some();
            self.placements.clear();
            self.backgrounds.clear();
            self.binding = Some(binding);
            self.revision = Some(revision);
            self.cell_size = (cell_width, cell_height);
            self.size = size;
            self.storage = frame.image_storage_generation;
            self.screen = frame.image_screen;
            self.placements_generation = frame.image_placements_generation;
            return Ok(changed);
        }
        backgrounds(frame, &mut self.scratch);
        let images_changed = !same_view
            || self.size != size
            || self.cell_size != (cell_width, cell_height)
            || self.screen != frame.image_screen
            || self.placements != frame.placements;
        let backgrounds_changed =
            self.background != frame.background || self.backgrounds != self.scratch;
        if !images_changed && !backgrounds_changed {
            self.revision = Some(revision);
            self.placements_generation = frame.image_placements_generation;
            self.storage = frame.image_storage_generation;
            return Ok(false);
        }
        self.binding = None;
        // Preserve native geometry and sort only the small placement index, never pixels.
        if images_changed {
            self.placements.clone_from(&frame.placements);
            self.order.clear();
            self.order.extend(0..self.placements.len());
            self.order.sort_by_key(|&i| {
                let p = &self.placements[i];
                (p.z, p.image_id, p.placement_id)
            });
        }
        self.background = frame.background;
        self.screen = frame.image_screen;
        self.storage = frame.image_storage_generation;
        self.placements_generation = frame.image_placements_generation;
        std::mem::swap(&mut self.backgrounds, &mut self.scratch);
        let under = pixmap(&mut self.under, size)?;
        under.fill(rgb(self.background));
        let over = pixmap(&mut self.over, size)?;
        if images_changed {
            over.fill(Color::TRANSPARENT);
        }
        for &index in &self.order {
            let placement = &self.placements[index];
            if placement.layer == "below_background" {
                view.with_image(placement.image_id, |image| {
                    composite(under, placement, &image, cell_width, cell_height)
                })?;
            }
        }
        for background in &self.backgrounds {
            fill_background(under, background, cell_width, cell_height);
        }
        for &index in &self.order {
            let placement = &self.placements[index];
            let target = match placement.layer {
                "below_text" => &mut *under,
                "above_text" if images_changed => &mut *over,
                _ => continue,
            };
            view.with_image(placement.image_id, |image| {
                composite(target, placement, &image, cell_width, cell_height)
            })?;
        }
        // Commit the fast-path identity only after every native borrow succeeds.
        self.binding = Some(binding);
        self.revision = Some(revision);
        self.cell_size = (cell_width, cell_height);
        self.size = size;
        Ok(true)
    }
}

fn pixmap(target: &mut Option<Pixmap>, (width, height): (u32, u32)) -> Result<&mut Pixmap> {
    if target
        .as_ref()
        .is_none_or(|p| p.width() != width || p.height() != height)
    {
        *target = Some(Pixmap::new(width, height).ok_or("image layer allocation failed")?);
    }
    Ok(target.as_mut().unwrap())
}

fn rgb(color: u32) -> Color {
    Color::from_rgba8((color >> 16) as u8, (color >> 8) as u8, color as u8, 255)
}

fn backgrounds(frame: &Frame, output: &mut Vec<Background>) {
    output.clear();
    for row in &frame.lines {
        if row.viewport_y < 0 || row.viewport_y as u32 >= frame.rows {
            continue;
        }
        for (column, cell) in row.cells.iter().take(frame.columns as usize).enumerate() {
            let color = if cell.selected {
                SELECTION_BACKGROUND
            } else {
                cell.bg
            };
            if color == frame.background && !cell.selected {
                continue;
            }
            if let Some(last) = output.last_mut()
                && last.row == row.viewport_y as u32
                && last.column + last.columns == column as u32
                && last.color == color
            {
                last.columns += 1;
            } else {
                output.push(Background {
                    column: column as u32,
                    row: row.viewport_y as u32,
                    columns: 1,
                    color,
                });
            }
        }
    }
}

fn fill_background(target: &mut Pixmap, bg: &Background, cw: u32, ch: u32) {
    let stride = target.width() as usize * 4;
    let color = [
        (bg.color >> 16) as u8,
        (bg.color >> 8) as u8,
        bg.color as u8,
        255,
    ];
    for y in bg.row * ch..(bg.row + 1) * ch {
        let start = y as usize * stride + (bg.column * cw) as usize * 4;
        let end = start + (bg.columns * cw) as usize * 4;
        for pixel in target.data_mut()[start..end].chunks_exact_mut(4) {
            pixel.copy_from_slice(&color);
        }
    }
}

fn composite(target: &mut Pixmap, p: &ImagePlacement, image: &ImageResource<'_>, cw: u32, ch: u32) {
    if p.width == 0 || p.height == 0 || p.source_width == 0 || p.source_height == 0 {
        return;
    }
    let left = i64::from(p.column) * i64::from(cw) + i64::from(p.offset_x);
    let top = i64::from(p.row) * i64::from(ch) + i64::from(p.offset_y);
    let x0 = left.max(0).min(i64::from(target.width()));
    let y0 = top.max(0).min(i64::from(target.height()));
    let x1 = (left + i64::from(p.width))
        .max(0)
        .min(i64::from(target.width()));
    let y1 = (top + i64::from(p.height))
        .max(0)
        .min(i64::from(target.height()));
    let channels = if image.format == "rgb" { 3 } else { 4 };
    let stride = target.width() as usize * 4;
    // Nearest-neighbor maps destination pixel centers into the cropped source.
    // Read straight native RGB(A) directly, and blend into premultiplied RGBA.
    for y in y0..y1 {
        let sy = u64::from(p.source_y)
            + ((y - top) as u64 * u64::from(p.source_height) + u64::from(p.source_height) / 2)
                / u64::from(p.height);
        if sy >= u64::from(image.height) {
            continue;
        }
        let source_row = sy as usize * image.width as usize * channels;
        let data = target.data_mut();
        for x in x0..x1 {
            let sx = u64::from(p.source_x)
                + ((x - left) as u64 * u64::from(p.source_width) + u64::from(p.source_width) / 2)
                    / u64::from(p.width);
            if sx >= u64::from(image.width) {
                continue;
            }
            let source = source_row + sx as usize * channels;
            let alpha = if channels == 4 {
                u32::from(image.pixels[source + 3])
            } else {
                255
            };
            if alpha == 0 {
                continue;
            }
            let offset = y as usize * stride + x as usize * 4;
            let target = &mut data[offset..offset + 4];
            for channel in 0..3 {
                target[channel] = ((u32::from(image.pixels[source + channel]) * alpha
                    + u32::from(target[channel]) * (255 - alpha)
                    + 127)
                    / 255) as u8;
            }
            target[3] = (alpha + (u32::from(target[3]) * (255 - alpha) + 127) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests;
