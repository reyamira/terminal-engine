//! Backend-independent terminal scenes, font shaping, and allocation limits.

pub(crate) mod grid;
pub(crate) mod images;
mod options;
mod scene;
mod shaping;
mod source;

pub use options::RenderOptions;
pub(crate) use scene::{Rectangle, Scene};
pub(crate) use shaping::{SharedText, TextResources};
pub use source::Source;

pub(crate) fn rgb(color: u32) -> cosmic_text::Color {
    cosmic_text::Color::rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}
