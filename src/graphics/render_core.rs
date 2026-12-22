//! Backend-independent terminal scenes, font shaping, and allocation limits.

pub(crate) mod appearance;
pub(crate) mod background;
mod capture;
#[cfg(feature = "render-gpu")]
mod cell_regions;
mod cursor;
#[cfg(feature = "render-gpu")]
pub(crate) mod fonts;
pub(crate) mod grid;
mod hyperlink;
pub(crate) mod images;
mod ime;
mod options;
mod scene;
pub(crate) mod search;
mod shaping;
mod source;
pub(crate) mod sync;
mod text_raster;

pub use appearance::{Appearance, CellColor};
pub use background::*;
pub use capture::{FrameCaptureOptions, RenderableFrame};
pub use cursor::{CursorRenderState, CursorShape};
pub use ime::{ImeAttribute, ImeComposition, ImeRect, ImeStyle, ImeUnderline};
pub use options::{EmojiPresentation, RenderOptions, ShapingBoundary, Typography};
pub(crate) use scene::{Rectangle, Scene};
pub(crate) use shaping::{SharedText, TextResources};
pub use source::Source;
pub(crate) use source::SourceIdentity;
pub use sync::SynchronizedOutputState;

pub(crate) fn rgb(color: u32) -> cosmic_text::Color {
    cosmic_text::Color::rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}

#[cfg(feature = "render-cpu")]
pub(crate) fn straight_alpha(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha != 255 && alpha != 0 {
            for c in &mut pixel[..3] {
                *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
}
