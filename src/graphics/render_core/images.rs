//! Shared Kitty image rules and cached viewport layers.
use super::{RenderOptions, Source, SourceIdentity, ime::ImeState, search::SearchHighlights};
#[cfg(test)]
use crate::Frame;
use crate::{Error, ErrorKind, ImagePlacement, ImageResource, Result};
use tiny_skia::{Color, Pixmap};

mod composition;
mod sampling;
use composition::{Background, backgrounds, composite, fill_background, pixmap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layer {
    BelowBackground,
    BelowText,
    AboveText,
}

impl Layer {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::BelowBackground => "below_background",
            Self::BelowText => "below_text",
            Self::AboveText => "above_text",
        }
    }
}

pub(crate) fn has_layer(placements: &[ImagePlacement], layer: Layer) -> bool {
    placements
        .iter()
        .any(|placement| placement.layer == layer.name())
}

pub(crate) fn validate_layers(placements: &[ImagePlacement]) -> Result<()> {
    if placements.iter().any(|placement| {
        ![Layer::BelowBackground, Layer::BelowText, Layer::AboveText]
            .into_iter()
            .any(|layer| placement.layer == layer.name())
    }) {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "unsupported terminal image layer",
        ));
    }
    Ok(())
}

pub(crate) fn compare_placements(a: &ImagePlacement, b: &ImagePlacement) -> std::cmp::Ordering {
    (a.z, a.image_id).cmp(&(b.z, b.image_id))
}

pub(crate) fn placement_origin(
    placement: &ImagePlacement,
    (cell_width, cell_height): (u32, u32),
    padding: u32,
) -> (i64, i64) {
    (
        i64::from(placement.column) * i64::from(cell_width)
            + i64::from(placement.offset_x)
            + i64::from(padding),
        i64::from(placement.row) * i64::from(cell_height)
            + i64::from(placement.offset_y)
            + i64::from(padding),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl Rect {
    pub(crate) fn placement(
        placement: &ImagePlacement,
        cell_size: (u32, u32),
        (width, height): (u32, u32),
        padding: u32,
    ) -> Option<Self> {
        if placement.source_width == 0 || placement.source_height == 0 {
            return None;
        }
        let (left, top) = placement_origin(placement, cell_size, padding);
        let padding = i64::from(padding);
        let rect = Self {
            x0: left.clamp(padding, i64::from(width) - padding) as u32,
            y0: top.clamp(padding, i64::from(height) - padding) as u32,
            x1: left
                .saturating_add(i64::from(placement.width))
                .clamp(padding, i64::from(width) - padding) as u32,
            y1: top
                .saturating_add(i64::from(placement.height))
                .clamp(padding, i64::from(height) - padding) as u32,
        };
        (rect.x0 < rect.x1 && rect.y0 < rect.y1).then_some(rect)
    }

    #[cfg(feature = "render-gpu")]
    pub(crate) fn clip_y(self, (y0, y1): (u32, u32)) -> Option<Self> {
        let rect = Self {
            y0: self.y0.max(y0),
            y1: self.y1.min(y1),
            ..self
        };
        (rect.y0 < rect.y1).then_some(rect)
    }

    #[cfg(feature = "render-gpu")]
    pub(crate) fn overlaps(self, other: Self) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }

    #[cfg(feature = "render-gpu")]
    pub(crate) fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }
}

/// Viewport layers; backends add padding. `under` uses premultiplied sRGB code values.
/// `over` stores sRGB-encoded premultiplied-linear RGB and linear alpha.
/// Its bytes are not tiny-skia premultiplied code values; only read its data.
#[derive(Default)]
pub(crate) struct Layers {
    pub under: Option<Pixmap>,
    pub over: Option<Pixmap>,
    binding: Option<SourceIdentity>,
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
    base_generation: u64,
    base_present: bool,
    background_opacity: u8,
}

impl Layers {
    /// Capture before text rendering; blend `over` after text. Reuse unchanged pixels.
    #[cfg(test)]
    pub(crate) fn update(
        &mut self,
        source: &mut Source<'_>,
        options: &RenderOptions,
    ) -> Result<bool> {
        self.update_with_context(
            source,
            options,
            None,
            0,
            &SearchHighlights::default(),
            &ImeState::default(),
        )
    }

    pub(crate) fn update_with_context(
        &mut self,
        source: &mut Source<'_>,
        options: &RenderOptions,
        base: Option<&Pixmap>,
        base_generation: u64,
        search: &SearchHighlights,
        ime: &ImeState,
    ) -> Result<bool> {
        let binding = source.cache_identity();
        let has_resources = !matches!(source, Source::Frame(_));
        let frame = source.frame()?;
        // Enforce the output budget, including padding, before allocating either layer.
        options.dimensions(frame.columns, frame.rows)?;
        let (cell_width, cell_height) = (options.cell_width, options.cell_height);
        let size = (frame.columns * cell_width, frame.rows * cell_height);
        let same_source = binding.is_some() && self.binding == binding;
        let revision = frame.revision;
        if frame.placements.is_empty() && base.is_none() {
            let changed = self.under.take().is_some() | self.over.take().is_some();
            self.placements.clear();
            self.order.clear();
            self.backgrounds.clear();
            self.base_present = false;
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
        if !has_resources && !frame.placements.is_empty() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "frame image rendering requires a session or view",
            ));
        }
        validate_layers(&frame.placements)?;
        if base.is_some_and(|base| (base.width(), base.height()) != size) {
            return Err(Error::data(
                "terminal background image dimensions do not match viewport",
            ));
        }
        backgrounds(frame, options, search, ime, &mut self.scratch);
        let images_changed = !same_source
            || self.size != size
            || self.cell_size != (cell_width, cell_height)
            || self.screen != frame.image_screen
            || self.storage != frame.image_storage_generation
            || self.image_limit != options.max_pixels
            || self.byte_limit != options.max_svg_bytes
            || self.placements != frame.placements
            || self.base_present != base.is_some()
            || self.base_generation != base_generation
            || self.background_opacity != options.appearance.background_alpha();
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
            self.order
                .sort_by(|&a, &b| compare_placements(&self.placements[a], &self.placements[b]));
        }
        self.background = frame.background;
        self.screen = frame.image_screen;
        self.storage = frame.image_storage_generation;
        self.placements_generation = frame.image_placements_generation;
        std::mem::swap(&mut self.backgrounds, &mut self.scratch);
        let under = pixmap(&mut self.under, size)?;
        if let Some(base) = base {
            under.data_mut().copy_from_slice(base.data());
        } else {
            under.fill(Color::from_rgba8(
                (self.background >> 16) as u8,
                (self.background >> 8) as u8,
                self.background as u8,
                options.appearance.background_alpha(),
            ));
        }
        if has_layer(&self.placements, Layer::AboveText) {
            let over = pixmap(&mut self.over, size)?;
            if images_changed {
                over.fill(Color::TRANSPARENT);
            }
        } else {
            self.over = None;
        }
        for &index in &self.order {
            let placement = &self.placements[index];
            if placement.layer == Layer::BelowBackground.name() {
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
                layer if layer == Layer::BelowText.name() => &mut *under,
                layer if layer == Layer::AboveText.name() && images_changed => {
                    self.over.as_mut().unwrap()
                }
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
        self.base_present = base.is_some();
        self.base_generation = base_generation;
        self.background_opacity = options.appearance.background_alpha();
        Ok(true)
    }
}

/// Validate borrowed source bytes before either backend reads or uploads them.
pub(crate) fn validate_image(image: &ImageResource<'_>, options: &RenderOptions) -> Result<usize> {
    let channels = validate_pixels(image, options.max_pixels)?;
    options.check_bytes(0, image.pixels.len())?;
    Ok(channels)
}

/// Shared decoded-pixel validation for capture, CPU sampling, and GPU upload.
pub(crate) fn validate_pixels(image: &ImageResource<'_>, max_pixels: u64) -> Result<usize> {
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
    if pixels > max_pixels {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "terminal image exceeds pixel limit",
        ));
    }
    if pixels
        .checked_mul(channels as u64)
        .and_then(|n| usize::try_from(n).ok())
        != Some(image.pixels.len())
    {
        return Err(Error::data("invalid terminal image pixel length"));
    }
    Ok(channels)
}

#[cfg(test)]
mod tests;
