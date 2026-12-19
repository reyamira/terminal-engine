use super::Session;
use crate::{Error, Result};
use libghostty_vt::terminal::image_exchange::DecodedImage;
use serde::{Deserialize, Serialize};

/// Decoded image acquired by the session owner, never a pathname or host grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquiredImage {
    pub image_id: u32,
    pub image_number: u32,
    pub width: u32,
    pub height: u32,
    /// Three for RGB or four for RGBA.
    pub channels: u8,
    pub transient: bool,
    pub pixels: Vec<u8>,
}

impl AcquiredImage {
    pub fn validate(&self) -> Result<()> {
        if self.width == 0
            || self.height == 0
            || self.width > 10000
            || self.height > 10000
            || !matches!(self.channels, 3 | 4)
        {
            return Err(Error::data("invalid acquired image dimensions or channels"));
        }
        let expected = u64::from(self.width) * u64::from(self.height) * u64::from(self.channels);
        if expected > 400 * 1024 * 1024 || expected != self.pixels.len() as u64 {
            return Err(Error::data("acquired image pixel length mismatch"));
        }
        Ok(())
    }

    pub(crate) fn decoded(&self) -> DecodedImage<'_> {
        DecodedImage {
            id: self.image_id,
            number: self.image_number,
            width: self.width,
            height: self.height,
            channels: self.channels,
            transient: self.transient,
            pixels: &self.pixels,
        }
    }

    pub(crate) fn acquire(image: DecodedImage<'_>) -> Self {
        Self {
            image_id: image.id,
            image_number: image.number,
            width: image.width,
            height: image.height,
            channels: image.channels,
            transient: image.transient,
            pixels: image.pixels.to_vec(),
        }
    }
}

/// One external transmission completed at a native APC boundary in this output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageTransfer {
    /// Byte offset immediately after the native APC completion boundary.
    pub offset: usize,
    pub image: AcquiredImage,
}

impl ImageTransfer {
    pub fn validate_all(bytes: &[u8], images: &[Self]) -> Result<()> {
        let mut previous = 0;
        for transfer in images {
            if transfer.offset <= previous || transfer.offset > bytes.len() {
                return Err(Error::data("invalid acquired image output offset"));
            }
            transfer.image.validate()?;
            previous = transfer.offset;
        }
        Ok(())
    }

    pub(crate) fn heap_capacity_bytes(images: &Vec<Self>) -> usize {
        images.iter().fold(
            images
                .capacity()
                .saturating_mul(std::mem::size_of::<Self>()),
            |total, transfer| total.saturating_add(transfer.image.pixels.capacity()),
        )
    }
}

impl Session {
    /// Apply owned decoded images without granting file, temporary-file or shared-memory access.
    /// Supply an empty slice for outputs without acquisitions, including chunked continuations.
    pub fn feed_with_images(&mut self, bytes: &[u8], images: &[ImageTransfer]) -> Result<()> {
        ImageTransfer::validate_all(bytes, images)?;
        let limit = self.terminal.kitty_image_storage_limit()?;
        if images
            .iter()
            .any(|transfer| transfer.image.pixels.len() as u64 > limit)
        {
            return Err(Error::data("acquired image exceeds session image budget"));
        }
        self.feed_images(bytes, images)
    }
}
