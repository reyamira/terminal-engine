//! Opt-in, bounded copies of render inputs. Ordinary `Frame` capture stays image-free.
use super::{
    Source,
    images::{self, validate_pixels},
    search::SearchHighlights,
};
use crate::{Error, ErrorKind, Frame, FrameCell, FrameRow, ImagePlacement, ImageResource, Result};
use std::mem::size_of;

#[cfg(feature = "interchange")]
mod exchange;

/// Limits for one detached renderable frame. Limits reject the entire capture.
/// `max_bytes` counts owned frame metadata, UTF-8, image pixels, and search ranges;
/// it excludes allocator overhead and the live source's existing memory.
#[derive(Clone, Debug)]
pub struct FrameCaptureOptions {
    pub max_bytes: usize,
    /// Maximum viewport area and total captured cells, including overscan.
    pub max_cells: usize,
    pub max_images: usize,
    pub max_placements: usize,
    /// Maximum pixels in each referenced image, before RGB/RGBA expansion.
    pub max_image_pixels: u64,
}

impl Default for FrameCaptureOptions {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            max_cells: 1_000_000,
            max_images: 4096,
            max_placements: 4096,
            max_image_pixels: 16 * 1024 * 1024,
        }
    }
}

struct OwnedImage {
    id: u32,
    width: u32,
    height: u32,
    format: &'static str,
    pixels: Vec<u8>,
    generation: u64,
}

impl OwnedImage {
    fn resource(&self) -> ImageResource<'_> {
        ImageResource {
            id: self.id,
            width: self.width,
            height: self.height,
            format: self.format,
            pixels: &self.pixels,
            generation: self.generation,
        }
    }
}

/// Immutable render inputs independent of the session or view that produced them.
///
/// Capture copies text, placements, referenced decoded Kitty pixels, and native
/// viewport search highlights. It never loads files, URLs, or external resources.
/// Renderer fonts and background configuration remain renderer-owned.
///
/// Use `Source::Captured(&capture)` with WGPU, or `render_captured` with the CPU
/// renderer. `frame()` still returns the cheap, image-free public frame contract.
pub struct RenderableFrame {
    pub(crate) id: uuid::Uuid,
    frame: Frame,
    images: Vec<OwnedImage>,
    pub(crate) search: SearchHighlights,
}

impl RenderableFrame {
    pub fn capture<'a>(
        source: impl Into<Source<'a>>,
        options: &FrameCaptureOptions,
    ) -> Result<Self> {
        let mut source = source.into();
        let mut budget = Budget {
            used: size_of::<Self>(),
            limit: options.max_bytes,
        };
        budget.add(0, 1)?;
        let frame = source.frame()?;
        check_frame(frame, options, &mut budget)?;
        images::validate_layers(&frame.placements)?;
        let frame = frame.clone();
        let mut ids = Vec::new();
        ids.try_reserve_exact(frame.placements.len())?;
        ids.extend(frame.placements.iter().map(|placement| placement.image_id));
        ids.sort_unstable();
        ids.dedup();
        if ids.len() > options.max_images {
            return Err(limit());
        }
        budget.add(ids.len(), size_of::<OwnedImage>())?;
        let mut images = Vec::new();
        images.try_reserve_exact(ids.len())?;
        for id in ids {
            let image = source.with_image(id, |image| -> Result<OwnedImage> {
                validate_pixels(&image, options.max_image_pixels)?;
                budget.add(image.pixels.len(), 1)?;
                let mut pixels = Vec::new();
                pixels.try_reserve_exact(image.pixels.len())?;
                pixels.extend_from_slice(image.pixels);
                Ok(OwnedImage {
                    id: image.id,
                    width: image.width,
                    height: image.height,
                    format: image.format,
                    pixels,
                    generation: image.generation,
                })
            })??;
            images.push(image);
        }
        for placement in &frame.placements {
            let index = images
                .binary_search_by_key(&placement.image_id, |image| image.id)
                .map_err(|_| Error::data("captured placement has no image"))?;
            validate_placement(placement, &images[index].resource())?;
        }
        let mut search = SearchHighlights::default();
        search.update_bounded(&mut source, budget.remaining())?;
        Ok(Self {
            id: uuid::Uuid::new_v4(),
            frame,
            images,
            search,
        })
    }

    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    /// Borrow only decoded, capture-owned RGB or RGBA pixels.
    pub fn with_image<T>(&self, id: u32, read: impl FnOnce(ImageResource<'_>) -> T) -> Result<T> {
        let index = self
            .images
            .binary_search_by_key(&id, |image| image.id)
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "image is not in detached capture"))?;
        Ok(read(self.images[index].resource()))
    }
}

fn check_frame(frame: &Frame, options: &FrameCaptureOptions, budget: &mut Budget) -> Result<()> {
    if u64::from(frame.columns) * u64::from(frame.rows) > options.max_cells as u64
        || frame.placements.len() > options.max_placements
    {
        return Err(limit());
    }
    budget.add(frame.placements.len(), size_of::<ImagePlacement>())?;
    budget.add(frame.preedit.len(), 1)?;
    let mut cells = 0usize;
    for rows in [&frame.lines, &frame.overscan_lines] {
        budget.add(rows.len(), size_of::<FrameRow>())?;
        for row in rows {
            cells = cells.checked_add(row.cells.len()).ok_or_else(limit)?;
            if cells > options.max_cells {
                return Err(limit());
            }
            budget.add(row.cells.len(), size_of::<FrameCell>())?;
            for cell in &row.cells {
                budget.add(cell.text.len(), 1)?;
            }
        }
    }
    Ok(())
}

fn validate_placement(placement: &ImagePlacement, image: &ImageResource<'_>) -> Result<()> {
    if placement.image_id != image.id
        || placement.generation != image.generation
        || placement.width == 0
        || placement.height == 0
        || placement.source_width == 0
        || placement.source_height == 0
        || placement
            .source_x
            .checked_add(placement.source_width)
            .is_none_or(|end| end > image.width)
        || placement
            .source_y
            .checked_add(placement.source_height)
            .is_none_or(|end| end > image.height)
    {
        return Err(Error::data("invalid captured image placement geometry"));
    }
    Ok(())
}

struct Budget {
    used: usize,
    limit: usize,
}
impl Budget {
    fn add(&mut self, count: usize, size: usize) -> Result<()> {
        self.used = count
            .checked_mul(size)
            .and_then(|bytes| self.used.checked_add(bytes))
            .filter(|used| *used <= self.limit)
            .ok_or_else(limit)?;
        Ok(())
    }
    fn remaining(&self) -> usize {
        self.limit - self.used
    }
}
fn limit() -> Error {
    Error::new(
        ErrorKind::LimitExceeded,
        "detached frame capture limit exceeded",
    )
}

#[cfg(test)]
mod tests;
