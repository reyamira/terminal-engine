//! Borrow native Kitty pixels and composite viewport-sized image layers.
use super::{RenderOptions, Source};
use crate::{Error, ErrorKind, Frame, FrameIdentity, ImagePlacement, ImageResource, Result};
use tiny_skia::{Color, Pixmap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Background {
    column: u32,
    row: u32,
    columns: u32,
    color: u32,
}

/// Premultiplied viewport layers. Backends add their configured padding.
#[derive(Default)]
pub(crate) struct Layers {
    pub under: Option<Pixmap>,
    pub over: Option<Pixmap>,
    binding: Option<FrameIdentity>,
    revision: Option<u64>,
    cell_size: (u32, u32),
    size: (u32, u32),
    background: u32,
    selection_background: u32,
    screen: u64,
    image_limit: u64,
    byte_limit: usize,
    storage: u64,
    placements_generation: u64,
    placements: Vec<ImagePlacement>,
    order: Vec<usize>,
    backgrounds: Vec<Background>,
    scratch: Vec<Background>,
}

impl Layers {
    /// Capture before text rendering; blend `over` after text. Reuse unchanged pixels.
    pub(crate) fn update(
        &mut self,
        source: &mut Source<'_>,
        options: &RenderOptions,
    ) -> Result<bool> {
        let binding = source.identity();
        let has_resources = !matches!(source, Source::Frame(_));
        let frame = source.frame()?;
        // Enforce the output budget, including padding, before allocating either layer.
        options.dimensions(frame.columns, frame.rows)?;
        let (cell_width, cell_height) = (options.cell_width, options.cell_height);
        let size = (frame.columns * cell_width, frame.rows * cell_height);
        let same_source = binding.is_some() && self.binding == binding;
        if same_source
            && self.revision == Some(frame.revision)
            && self.cell_size == (cell_width, cell_height)
            && self.size == size
            && self.storage == frame.image_storage_generation
            && self.screen == frame.image_screen
            && self.placements_generation == frame.image_placements_generation
            && self.selection_background == options.selection_background
            && self.image_limit == options.max_pixels
            && self.byte_limit == options.max_svg_bytes
        {
            return Ok(false);
        }
        let revision = frame.revision;
        if frame.placements.is_empty() {
            let changed = self.under.take().is_some() | self.over.take().is_some();
            self.placements.clear();
            self.order.clear();
            self.backgrounds.clear();
            self.binding = binding;
            self.revision = Some(revision);
            self.cell_size = (cell_width, cell_height);
            self.size = size;
            self.storage = frame.image_storage_generation;
            self.screen = frame.image_screen;
            self.placements_generation = frame.image_placements_generation;
            self.selection_background = options.selection_background;
            self.image_limit = options.max_pixels;
            self.byte_limit = options.max_svg_bytes;
            return Ok(changed);
        }
        if !has_resources {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "frame image rendering requires a session or view",
            ));
        }
        for placement in &frame.placements {
            if !matches!(
                placement.layer,
                "below_background" | "below_text" | "above_text"
            ) {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "unsupported terminal image layer",
                ));
            }
        }
        backgrounds(frame, options.selection_background, &mut self.scratch);
        let images_changed = !same_source
            || self.size != size
            || self.cell_size != (cell_width, cell_height)
            || self.screen != frame.image_screen
            || self.storage != frame.image_storage_generation
            || self.image_limit != options.max_pixels
            || self.byte_limit != options.max_svg_bytes
            || self.placements != frame.placements;
        let backgrounds_changed =
            self.background != frame.background || self.backgrounds != self.scratch;
        if !images_changed && !backgrounds_changed {
            self.revision = Some(revision);
            self.placements_generation = frame.image_placements_generation;
            self.selection_background = options.selection_background;
            return Ok(false);
        }
        // An error must prevent the next call from reusing partly painted layers.
        self.binding = None;
        if images_changed {
            self.placements.clone_from(&frame.placements);
            self.order.clear();
            self.order.extend(0..self.placements.len());
            self.order.sort_unstable_by_key(|&i| {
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
        under.fill(Color::from_rgba8(
            (self.background >> 16) as u8,
            (self.background >> 8) as u8,
            self.background as u8,
            255,
        ));
        if self.placements.iter().any(|p| p.layer == "above_text") {
            let over = pixmap(&mut self.over, size)?;
            if images_changed {
                over.fill(Color::TRANSPARENT);
            }
        } else {
            self.over = None;
        }
        for &index in &self.order {
            let placement = &self.placements[index];
            if placement.layer == "below_background" {
                source.with_image(placement.image_id, |image| {
                    composite(under, placement, &image, cell_width, cell_height, options)
                })??;
            }
        }
        for background in &self.backgrounds {
            fill_background(under, background, cell_width, cell_height);
        }
        for &index in &self.order {
            let placement = &self.placements[index];
            let target = match placement.layer {
                "below_text" => &mut *under,
                "above_text" if images_changed => self.over.as_mut().unwrap(),
                _ => continue,
            };
            source.with_image(placement.image_id, |image| {
                composite(target, placement, &image, cell_width, cell_height, options)
            })??;
        }
        // Publish the cache identity only after every native borrow succeeds.
        self.binding = binding;
        self.image_limit = options.max_pixels;
        self.byte_limit = options.max_svg_bytes;
        self.revision = Some(revision);
        self.cell_size = (cell_width, cell_height);
        self.size = size;
        self.selection_background = options.selection_background;
        Ok(true)
    }
}

fn pixmap(target: &mut Option<Pixmap>, (width, height): (u32, u32)) -> Result<&mut Pixmap> {
    if target
        .as_ref()
        .is_none_or(|p| p.width() != width || p.height() != height)
    {
        *target = Some(Pixmap::new(width, height).ok_or_else(|| {
            Error::new(
                ErrorKind::LimitExceeded,
                "cannot allocate terminal image layer",
            )
        })?);
    }
    Ok(target.as_mut().unwrap())
}

fn backgrounds(frame: &Frame, selection_background: u32, output: &mut Vec<Background>) {
    output.clear();
    for row in &frame.lines {
        if row.viewport_y < 0 || row.viewport_y as u32 >= frame.rows {
            continue;
        }
        for (column, cell) in row.cells.iter().take(frame.columns as usize).enumerate() {
            let color = if cell.selected {
                selection_background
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

fn composite(
    target: &mut Pixmap,
    p: &ImagePlacement,
    image: &ImageResource<'_>,
    cw: u32,
    ch: u32,
    options: &RenderOptions,
) -> Result<()> {
    let channels = match image.format {
        "rgb" => 3,
        "rgba" => 4,
        _ => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "unsupported terminal image format",
            ));
        }
    };
    let pixels = u64::from(image.width) * u64::from(image.height);
    if image.width == 0 || image.height == 0 {
        return Err(Error::data("terminal image dimensions must be nonzero"));
    }
    if pixels > options.max_pixels {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "terminal image exceeds pixel limit",
        ));
    }
    let expected = pixels
        .checked_mul(channels as u64)
        .and_then(|n| usize::try_from(n).ok());
    if expected != Some(image.pixels.len()) {
        return Err(Error::data("invalid terminal image pixel length"));
    }
    options.check_bytes(0, image.pixels.len())?;
    if p.width == 0 || p.height == 0 || p.source_width == 0 || p.source_height == 0 {
        return Ok(());
    }
    let left = i64::from(p.column) * i64::from(cw) + i64::from(p.offset_x);
    let top = i64::from(p.row) * i64::from(ch) + i64::from(p.offset_y);
    let x0 = left.clamp(0, i64::from(target.width()));
    let y0 = top.clamp(0, i64::from(target.height()));
    let x1 = left
        .saturating_add(i64::from(p.width))
        .clamp(0, i64::from(target.width()));
    let y1 = top
        .saturating_add(i64::from(p.height))
        .clamp(0, i64::from(target.height()));
    let stride = target.width() as usize * 4;
    // Read straight native RGB(A), and blend into premultiplied RGBA.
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
    Ok(())
}

#[cfg(test)]
mod tests;
