//! Portable CPU screenshots of native sessions and independent views.
//!
//! `resvg` shapes text with system or caller-supplied fonts and rasterizes without
//! a display server or GPU. Set the session's cell size to the renderer's cell
//! size when images must align exactly. Font files make output reproducible on
//! machines with different installed fonts. Blink is captured in its visible phase.

mod svg;
#[cfg(test)]
mod tests;

use crate::{Error, ErrorKind, Frame, ImageResource, Result, Session, View};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use resvg::{tiny_skia, usvg};
use std::path::{Path, PathBuf};

/// Font, cell geometry, appearance, and allocation limits for a CPU renderer.
#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub font_family: String,
    /// Font size in output pixels, not points.
    pub font_size: f32,
    pub cell_width: u32,
    pub cell_height: u32,
    /// Text baseline measured down from the cell's top edge.
    pub baseline: f32,
    pub padding: u32,
    pub load_system_fonts: bool,
    pub font_files: Vec<PathBuf>,
    pub selection_background: u32,
    pub selection_foreground: u32,
    pub show_cursor: bool,
    /// Limits both the output bitmap and each decoded image resource.
    pub max_pixels: u64,
    /// Bounds generated SVG, including embedded image data.
    pub max_svg_bytes: usize,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            font_family: "monospace".into(),
            font_size: 16.0,
            cell_width: 10,
            cell_height: 22,
            baseline: 16.0,
            padding: 24,
            load_system_fonts: true,
            font_files: Vec::new(),
            selection_background: 0x364f73,
            selection_foreground: 0xf4f7ff,
            show_cursor: true,
            max_pixels: 16_777_216,
            max_svg_bytes: 32 * 1024 * 1024,
        }
    }
}

/// Reusable font database and rendering configuration. No process or window is created.
pub struct Renderer {
    options: RenderOptions,
    fonts: usvg::FontdbResolver,
}

/// An opaque, sRGB screenshot. All alpha bytes are 255, so RGBA is straight RGBA8.
pub struct Screenshot {
    pixels: tiny_skia::Pixmap,
}

impl Screenshot {
    pub fn width(&self) -> u32 {
        self.pixels.width()
    }
    pub fn height(&self) -> u32 {
        self.pixels.height()
    }
    pub fn rgba(&self) -> &[u8] {
        self.pixels.data()
    }
    pub fn png(&self) -> Result<Vec<u8>> {
        self.pixels.encode_png().map_err(Error::data)
    }
    pub fn save_png(&self, path: impl AsRef<Path>) -> Result<()> {
        std::fs::write(path, self.png()?).map_err(Error::from)
    }
}

impl Renderer {
    pub fn new(options: RenderOptions) -> Result<Self> {
        if options.cell_width == 0
            || options.cell_height == 0
            || options.cell_width > 4096
            || options.cell_height > 4096
            || !options.font_size.is_finite()
            || options.font_size <= 0.0
            || options.font_size > 4096.0
            || !options.baseline.is_finite()
            || options.baseline < 0.0
            || options.baseline > options.cell_height as f32
            || options.font_family.trim().is_empty()
            || options.max_pixels == 0
            || options.max_svg_bytes == 0
        {
            return Err(Error::invalid("invalid headless font, geometry, or limits"));
        }
        svg::check_bytes(
            0,
            options
                .font_family
                .len()
                .checked_mul(6)
                .ok_or_else(svg::limit)?,
            &options,
        )?;
        let mut fonts = usvg::fontdb::Database::new();
        if options.load_system_fonts {
            fonts.load_system_fonts();
        }
        for path in &options.font_files {
            fonts.load_font_file(path)?;
        }
        if fonts.faces().next().is_none() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "headless rendering needs a system font or a supplied font file",
            ));
        }
        // Font files do not configure generic families. Resolve those even when
        // the caller disables system fonts or requests an unavailable family.
        use usvg::fontdb::{Family, Query};
        if fonts
            .query(&Query {
                families: &[Family::Monospace],
                ..Default::default()
            })
            .is_none()
        {
            let family = fonts
                .faces()
                .find(|face| face.monospaced)
                .or_else(|| fonts.faces().next())
                .and_then(|face| face.families.first())
                .map(|family| family.0.clone());
            if let Some(family) = family {
                fonts.set_monospace_family(family);
            }
        }
        if fonts
            .query(&Query {
                families: &[Family::Serif],
                ..Default::default()
            })
            .is_none()
        {
            let family = fonts
                .faces()
                .next()
                .and_then(|face| face.families.first())
                .map(|family| family.0.clone());
            if let Some(family) = family {
                fonts.set_serif_family(family);
            }
        }
        Ok(Self {
            options,
            fonts: usvg::FontdbResolver::new(move || fonts),
        })
    }

    pub fn options(&self) -> &RenderOptions {
        &self.options
    }

    pub fn render_session(&self, session: &mut Session) -> Result<Screenshot> {
        let scene = svg::scene(session.frame()?, &self.options)?;
        self.finish(scene, |id| {
            session.with_image(id, |image| self.image(image))?
        })
    }

    pub fn render_view(&self, view: &mut View) -> Result<Screenshot> {
        let scene = svg::scene(view.frame()?, &self.options)?;
        self.finish(scene, |id| {
            view.with_terminal(|terminal| {
                crate::images::with_resource(terminal, id, |image| self.image(image))?
            })
        })
    }

    /// Render a captured frame without image resources. Image placements require
    /// `render_session` or `render_view` so the native image remains alive.
    pub fn render_frame(&self, frame: &Frame) -> Result<Screenshot> {
        if !frame.placements.is_empty() {
            return Err(Error::invalid(
                "use render_session or render_view for image placements",
            ));
        }
        self.finish(svg::scene(frame, &self.options)?, |_| unreachable!())
    }

    fn finish(
        &self,
        mut scene: svg::Scene,
        mut image: impl FnMut(u32) -> Result<String>,
    ) -> Result<Screenshot> {
        scene.images.sort_unstable();
        scene.images.dedup();
        scene.document.push_str("<defs>");
        for id in scene.images {
            let resource = image(id)?;
            svg::check_bytes(scene.document.len(), resource.len(), &self.options)?;
            scene.document.push_str(&resource);
        }
        scene.document.push_str("</defs></svg>");
        svg::check_bytes(scene.document.len(), 0, &self.options)?;
        let mut options = usvg::Options::default();
        options.font_family = self.options.font_family.clone();
        options.font_size = self.options.font_size;
        let resolvers = usvg::Resolvers {
            font: &self.fonts,
            ..Default::default()
        };
        let tree =
            usvg::Tree::from_str(&scene.document, &options, &resolvers).map_err(Error::data)?;
        let mut pixels = tiny_skia::Pixmap::new(scene.width, scene.height)
            .ok_or_else(|| Error::new(ErrorKind::LimitExceeded, "cannot allocate screenshot"))?;
        resvg::render(
            &tree,
            tiny_skia::Transform::identity(),
            &mut pixels.as_mut(),
        );
        Ok(Screenshot { pixels })
    }

    fn image(&self, image: ImageResource<'_>) -> Result<String> {
        svg::check_pixels(image.width, image.height, &self.options)?;
        let channels = match image.format {
            "rgb" => 3,
            "rgba" => 4,
            _ => {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "unsupported headless image format",
                ));
            }
        };
        let expected = u64::from(image.width) * u64::from(image.height) * channels;
        if usize::try_from(expected).ok() != Some(image.pixels.len()) {
            return Err(Error::data("invalid headless image length"));
        }
        let mut pixmap = tiny_skia::Pixmap::new(image.width, image.height).ok_or_else(|| {
            Error::new(ErrorKind::LimitExceeded, "cannot allocate terminal image")
        })?;
        for (src, dst) in image
            .pixels
            .chunks_exact(channels as usize)
            .zip(pixmap.pixels_mut())
        {
            *dst = tiny_skia::ColorU8::from_rgba(
                src[0],
                src[1],
                src[2],
                if channels == 4 { src[3] } else { 255 },
            )
            .premultiply();
        }
        let png = pixmap.encode_png().map_err(Error::data)?;
        let encoded_len = png
            .len()
            .checked_add(2)
            .and_then(|n| n.checked_div(3))
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(svg::limit)?;
        svg::check_bytes(encoded_len, 256, &self.options)?;
        Ok(format!(
            "<image id=\"image{}\" width=\"{}\" height=\"{}\" href=\"data:image/png;base64,{}\"/>",
            image.id,
            image.width,
            image.height,
            STANDARD.encode(png)
        ))
    }
}
