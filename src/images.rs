use crate::{
    Result,
    model::{ImagePlacement, ImageResource},
};
use libghostty_vt::{
    Terminal,
    kitty::graphics::ImageFormat,
    render::{ImageIterator, ImageLayer, ImageProtocol, Snapshot},
};

pub struct Images {
    iterator: ImageIterator<'static>,
    pub generation: Option<u64>,
    pub storage_generation: u64,
    pub image_count: usize,
    ids: Vec<u32>,
}

impl Images {
    pub fn new() -> Result<Self> {
        Ok(Self {
            iterator: ImageIterator::new()?,
            generation: None,
            storage_generation: 0,
            image_count: 0,
            ids: Vec::new(),
        })
    }

    pub fn update(
        &mut self,
        snapshot: &Snapshot<'static, '_>,
        terminal: &Terminal<'_, '_>,
        screen_changed: bool,
        placements: &mut Vec<ImagePlacement>,
    ) -> Result<bool> {
        let storage_generation = terminal.kitty_graphics().and_then(|g| g.generation())?;
        let generation = snapshot.image_placements_generation()?;
        let changed = screen_changed
            || self.generation != Some(generation)
            || self.storage_generation != storage_generation;
        if !changed {
            return Ok(false);
        }
        placements.clear();
        self.ids.clear();
        let mut iterator = self.iterator.update(snapshot)?;
        while let Some(image) = iterator.next() {
            if !matches!(image.protocol(), Ok(ImageProtocol::Kitty)) {
                continue;
            }
            placements.try_reserve(1)?;
            let image_id = image.image_id()?;
            self.ids.try_reserve(1)?;
            self.ids.push(image_id);
            placements.push(ImagePlacement {
                generation: image.image_generation()?,
                image_id,
                placement_id: image.kitty_placement_id()?.unwrap_or(0),
                layer: match image.layer()? {
                    ImageLayer::BelowBackground => "below_background",
                    ImageLayer::BelowText => "below_text",
                    ImageLayer::AboveText => "above_text",
                },
                z: image.z()?,
                column: image.viewport_col()?,
                row: image.viewport_row()?,
                offset_x: image.cell_offset_x()?,
                offset_y: image.cell_offset_y()?,
                width: image.pixel_width()?,
                height: image.pixel_height()?,
                source_x: image.source_x()?,
                source_y: image.source_y()?,
                source_width: image.source_width()?,
                source_height: image.source_height()?,
            });
        }
        self.ids.sort_unstable();
        self.ids.dedup();
        self.image_count = self.ids.len();
        self.generation = Some(generation);
        self.storage_generation = storage_generation;
        Ok(true)
    }
}

// The visitor keeps native graphics handles alive and cannot return borrowed pixels.
pub fn with_resource<R>(
    terminal: &Terminal<'_, '_>,
    id: u32,
    visitor: impl FnOnce(ImageResource<'_>) -> R,
) -> Result<R> {
    let graphics = terminal.kitty_graphics()?;
    let image = graphics.image(id).ok_or("image is no longer stored")?;
    let generation = image.generation()?;
    let width = image.width()?;
    let height = image.height()?;
    let (format, channels) = match image.format()? {
        ImageFormat::Rgb => ("rgb", 3usize),
        ImageFormat::Rgba => ("rgba", 4usize),
        _ => return Err("unsupported native image pixel format".into()),
    };
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(channels))
        .ok_or("image size overflow")?;
    if width == 0 || height == 0 {
        return Err("image dimensions must be nonzero".into());
    }
    let pixels = image.data()?.ok_or("image pixels are incomplete")?;
    if pixels.len() != expected {
        return Err("native image pixel length mismatch".into());
    }
    Ok(visitor(ImageResource {
        id,
        generation,
        pixels,
        width,
        height,
        format,
    }))
}
