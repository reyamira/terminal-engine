//! Portable CPU screenshots of native sessions and independent views.
//!
//! Text uses system or caller-supplied fonts and renders without a display server
//! or GPU. Set the session's cell size to the renderer's cell size when images
//! must align exactly. Font files make output reproducible across machines.
//! Retained targets expose cursor and synchronized-output deadlines.

#[cfg(test)]
mod tests;

pub use crate::render_core::{
    Appearance, CellColor, CursorRenderState, CursorShape, ImeRect, RenderOptions,
    SynchronizedOutputState, background::*,
};
use crate::render_core::{Rectangle, Scene, SharedText, Source, TextResources, rgb};
use crate::{Error, ErrorKind, Frame, Result, Session, View};
use std::{cell::RefCell, path::Path, rc::Rc};
use tiny_skia::{Paint, Pixmap, Rect, Transform};

/// Reusable font database and rendering configuration. No process or window is created.
pub struct Renderer {
    options: RenderOptions,
    resources: SharedText,
}

/// An sRGB screenshot. `rgba()` returns straight alpha; drawing uses premultiplied pixels.
pub struct Screenshot {
    pixels: std::sync::Arc<Pixmap>,
    straight: std::sync::OnceLock<Vec<u8>>,
    translucent: bool,
}

impl Screenshot {
    pub fn width(&self) -> u32 {
        self.pixels.width()
    }
    pub fn height(&self) -> u32 {
        self.pixels.height()
    }
    pub fn rgba(&self) -> &[u8] {
        if !self.translucent {
            return self.pixels.data();
        }
        self.straight.get_or_init(|| {
            let mut data = self.pixels.data().to_vec();
            crate::render_core::straight_alpha(&mut data);
            data
        })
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
        let resources = Rc::new(RefCell::new(TextResources::new(&options)?));
        Ok(Self { options, resources })
    }

    pub fn options(&self) -> &RenderOptions {
        &self.options
    }

    /// Create an incremental target sharing this renderer's font and glyph caches.
    /// Each target must track one session or view; invalidate it before switching sources.
    pub fn target(&self) -> Target {
        Target {
            scene: Scene::new(self.resources.clone(), self.options.clone()),
            screenshot: None,
        }
    }

    pub fn render_session(&self, session: &mut Session) -> Result<Screenshot> {
        let mut target = self.target();
        target.render_session(session)?;
        Ok(target.screenshot.unwrap())
    }

    pub fn render_view(&self, view: &mut View) -> Result<Screenshot> {
        let mut target = self.target();
        target.render_view(view)?;
        Ok(target.screenshot.unwrap())
    }

    /// Render a captured frame without image resources. Image placements require
    /// `render_session` or `render_view` so the native image remains alive.
    pub fn render_frame(&self, frame: &Frame) -> Result<Screenshot> {
        let mut target = self.target();
        target.render_frame(frame)?;
        Ok(target.screenshot.unwrap())
    }
}

/// A reusable CPU bitmap and incremental scene, with renderer-owned shared caches.
/// Rendering updates the bitmap in place. Reading its RGBA bytes does not copy them.
/// The target keeps its resources alive after the renderer is dropped.
pub struct Target {
    pub(crate) scene: Scene,
    screenshot: Option<Screenshot>,
}

impl Target {
    /// Earliest host wake-up for cursor blinking or synchronized output release.
    pub fn next_deadline(&self) -> Option<std::time::Instant> {
        self.scene.next_deadline()
    }

    pub fn synchronized_output(&self) -> SynchronizedOutputState {
        self.scene.sync.state()
    }

    /// Force a full redraw on the next render, for example after switching views.
    pub fn invalidate(&mut self) {
        self.scene.invalidate();
    }

    /// Return the most recently rendered bitmap, if a render has completed.
    pub fn screenshot(&self) -> Option<&Screenshot> {
        self.screenshot.as_ref()
    }

    pub fn render_session(&mut self, session: &mut Session) -> Result<&Screenshot> {
        self.render(Source::Session(session))
    }

    pub fn render_view(&mut self, view: &mut View) -> Result<&Screenshot> {
        self.render(Source::View(view))
    }

    /// Render a captured frame. Native image placements require a session or view.
    pub fn render_frame(&mut self, frame: &Frame) -> Result<&Screenshot> {
        if !frame.placements.is_empty() {
            return Err(Error::invalid(
                "use render_session or render_view for image placements",
            ));
        }
        self.render(Source::Frame(frame))
    }

    pub(crate) fn snapshot(&self) -> Screenshot {
        let current = self.screenshot.as_ref().expect("just rendered");
        Screenshot {
            pixels: current.pixels.clone(),
            straight: Default::default(),
            translucent: current.translucent,
        }
    }

    fn render(&mut self, mut source: Source<'_>) -> Result<&Screenshot> {
        if !self.scene.sync.same_source(&source) {
            self.screenshot = None;
            self.scene.invalidate();
        }
        let held = self.scene.hold(&mut source)?;
        if held && self.screenshot.is_some() {
            return Ok(self.screenshot.as_ref().unwrap());
        }
        let previous_background = self.scene.background;
        if held {
            // A new held source has no committed rows. Never reuse another session's paint.
            self.scene.rows.clear();
            let frame = source.frame()?;
            (self.scene.width, self.scene.height) =
                self.scene.options.dimensions(frame.columns, frame.rows)?;
            self.scene.background = frame.background;
        } else if let Err(error) = self.scene.update(source) {
            self.scene.invalidate();
            return Err(error);
        }
        let resized = self.screenshot.as_ref().is_none_or(|screenshot| {
            screenshot.width() != self.scene.width || screenshot.height() != self.scene.height
        });
        if resized {
            let pixels = Pixmap::new(self.scene.width, self.scene.height).ok_or_else(|| {
                self.scene.invalidate();
                Error::new(ErrorKind::LimitExceeded, "cannot allocate screenshot")
            })?;
            self.screenshot = Some(Screenshot {
                pixels: std::sync::Arc::new(pixels),
                straight: Default::default(),
                translucent: self.scene.options.appearance.background_alpha() < 255,
            });
        }
        let screenshot = self.screenshot.as_mut().unwrap();
        let repaint = resized || previous_background != self.scene.background;
        if repaint || !self.scene.dirty.is_empty() {
            screenshot.straight.take();
            rasterize(
                &self.scene,
                std::sync::Arc::make_mut(&mut screenshot.pixels),
                repaint,
            );
        }
        Ok(screenshot)
    }
}

fn rectangles(pixmap: &mut Pixmap, rectangles: &[Rectangle], padding: u32) {
    let padding = padding as f32;
    let right = pixmap.width() as f32 - padding;
    let bottom = pixmap.height() as f32 - padding;
    for rect in rectangles {
        let mut paint = Paint::default();
        paint.set_color_rgba8(
            (rect.color >> 16) as u8,
            (rect.color >> 8) as u8,
            rect.color as u8,
            rect.opacity,
        );
        let x = (rect.x + padding).max(padding);
        let y = (rect.y + padding).max(padding);
        let width = (rect.x + padding + rect.width).min(right) - x;
        let height = (rect.y + padding + rect.height).min(bottom) - y;
        if let Some(bounds) = Rect::from_xywh(x, y, width, height) {
            pixmap.fill_rect(bounds, &paint, Transform::identity(), None);
        }
    }
}

fn rasterize(scene: &Scene, pixmap: &mut Pixmap, repaint: bool) {
    if !repaint && scene.dirty.is_empty() {
        return;
    }
    let options = &scene.options;
    let padding = options.padding as usize;
    let width = pixmap.width() as usize;
    let viewport_width = width - padding * 2;
    let viewport_height = pixmap.height() as usize - padding * 2;
    let stride = width * 4;
    let layer_stride = viewport_width * 4;
    let background = rgb(scene.background);
    let alpha = options.appearance.background_alpha();
    let background =
        tiny_skia::ColorU8::from_rgba(background.r(), background.g(), background.b(), alpha)
            .premultiply();
    let background = [
        background.red(),
        background.green(),
        background.blue(),
        alpha,
    ];
    if repaint {
        for pixel in pixmap.data_mut().chunks_exact_mut(4) {
            pixel.copy_from_slice(&background);
        }
    }
    let mut shared = scene.resources.borrow_mut();
    let TextResources { fonts, swash, .. } = &mut *shared;
    let count = if repaint {
        scene.rows.len()
    } else {
        scene.dirty.len()
    };
    for index in 0..count {
        let row_index = if repaint { index } else { scene.dirty[index] };
        let top = (row_index * options.cell_height as usize).min(viewport_height);
        let bottom = (top + options.cell_height as usize).min(viewport_height);
        for y in top..bottom {
            let start = (y + padding) * stride + padding * 4;
            let target = &mut pixmap.data_mut()[start..start + layer_stride];
            if let Some(under) = scene
                .layers
                .under
                .as_ref()
                .or(scene.background_layer.pixels.as_ref())
            {
                target.copy_from_slice(&under.data()[y * layer_stride..(y + 1) * layer_stride]);
            } else {
                for pixel in target.chunks_exact_mut(4) {
                    pixel.copy_from_slice(&background);
                }
            }
        }
        let row = &scene.rows[row_index];
        if scene.layers.under.is_none() {
            rectangles(pixmap, &row.backgrounds, options.padding);
        }
        if let Some(cursor) = &row.cursor {
            rectangles(pixmap, std::slice::from_ref(cursor), options.padding);
        }
        let data = pixmap.data_mut();
        for text in &row.text {
            for glyph in &text.buffer.glyphs {
                let physical = glyph.physical((text.x, text.y + options.baseline), 1.0);
                swash.with_pixels(
                    fonts,
                    physical.cache_key,
                    rgb(text.color),
                    |dx, dy, color| {
                        let x = physical.x + dx;
                        let y = physical.y + dy;
                        if x < text.x as i32
                            || x >= (text.x + text.width) as i32
                            || y < text.y as i32
                            || y >= (text.y + options.cell_height as f32) as i32
                            || x < 0
                            || x >= viewport_width as i32
                            || y < 0
                            || y >= viewport_height as i32
                        {
                            return;
                        }
                        let offset = (y as usize + padding) * stride + (x as usize + padding) * 4;
                        let alpha = (u32::from(color.a()) * u32::from(text.opacity) + 127) / 255;
                        data[offset + 3] = (alpha
                            + (u32::from(data[offset + 3]) * (255 - alpha) + 127) / 255)
                            as u8;
                        for (channel, source) in
                            [color.r(), color.g(), color.b()].into_iter().enumerate()
                        {
                            data[offset + channel] = ((u32::from(source) * alpha
                                + u32::from(data[offset + channel]) * (255 - alpha)
                                + 127)
                                / 255) as u8;
                        }
                    },
                );
            }
        }
        rectangles(pixmap, &row.decorations, options.padding);
        if let Some(over) = &scene.layers.over {
            for y in top..bottom {
                let start = (y + padding) * stride + padding * 4;
                for (target, source) in pixmap.data_mut()[start..start + layer_stride]
                    .chunks_exact_mut(4)
                    .zip(over.data()[y * layer_stride..(y + 1) * layer_stride].chunks_exact(4))
                {
                    let alpha = f32::from(source[3]) / 255.0;
                    if alpha == 0.0 {
                        continue;
                    }
                    let dst_alpha = f32::from(target[3]) / 255.0;
                    let out_alpha = alpha + dst_alpha * (1.0 - alpha);
                    for channel in 0..3 {
                        let src = fast_srgb8::srgb8_to_f32(source[channel]);
                        let dst = if dst_alpha == 0.0 {
                            0.0
                        } else {
                            fast_srgb8::srgb8_to_f32(
                                (f32::from(target[channel]) / dst_alpha).round() as u8,
                            ) * dst_alpha
                        };
                        let straight =
                            fast_srgb8::f32_to_srgb8((src + dst * (1.0 - alpha)) / out_alpha);
                        target[channel] = (f32::from(straight) * out_alpha).round() as u8;
                    }
                    target[3] = (out_alpha * 255.0).round() as u8;
                }
            }
        }
    }
}
