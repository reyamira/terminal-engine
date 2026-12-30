//! Portable CPU screenshots of native sessions and independent views.
//!
//! Text uses system or caller-supplied fonts and renders without a display server
//! or GPU. Set the session's cell size to the renderer's cell size when images
//! must align exactly. Font files make output reproducible across machines.
//! Retained targets expose cursor and synchronized-output deadlines.

#[cfg(test)]
mod tests;

pub use crate::render_core::{
    Appearance, CellColor, CursorRenderState, CursorShape, EmojiPresentation, FrameCaptureOptions,
    ImeAttribute, ImeComposition, ImeRect, ImeStyle, ImeUnderline, RenderOptions, RenderableFrame,
    ShapingBoundary, Source, SynchronizedOutputState, Typography, background::*,
};
use crate::render_core::{
    Rectangle, Scene, SharedText, TextResources, appearance::blend_pixel, rgb,
};
use crate::{Error, ErrorKind, Frame, Result, Session, View};
use std::{cell::RefCell, path::Path, rc::Rc};
use tiny_skia::Pixmap;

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

    /// Render an owned capture, including its retained image resources.
    pub fn render_captured(&self, frame: &RenderableFrame) -> Result<Screenshot> {
        let mut target = self.target();
        target.render_captured(frame)?;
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
    pub fn next_deadline(&self) -> Option<web_time::Instant> {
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

    /// Render an owned capture without borrowing a native session or view.
    pub fn render_captured(&mut self, frame: &RenderableFrame) -> Result<&Screenshot> {
        self.render(Source::Captured(frame))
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
    let stride = pixmap.width() as usize * 4;
    let right = pixmap.width() - padding;
    let bottom = pixmap.height() - padding;
    for rect in rectangles {
        let left = (rect.x + padding as f32).max(padding as f32);
        let top = (rect.y + padding as f32).max(padding as f32);
        let end_x = (rect.x + rect.width + padding as f32).min(right as f32);
        let end_y = (rect.y + rect.height + padding as f32).min(bottom as f32);
        let color = [
            (rect.color >> 16) as u8,
            (rect.color >> 8) as u8,
            rect.color as u8,
        ];
        if left >= end_x || top >= end_y {
            continue;
        }
        if rect.opacity == 255 && [left, top, end_x, end_y].iter().all(|v| v.fract() == 0.0) {
            let color =
                tiny_skia::ColorU8::from_rgba(color[0], color[1], color[2], 255).premultiply();
            let width = pixmap.width() as usize;
            for row in pixmap
                .pixels_mut()
                .chunks_exact_mut(width)
                .take(end_y as usize)
                .skip(top as usize)
            {
                row[left as usize..end_x as usize].fill(color);
            }
            continue;
        }
        let linear = color.map(fast_srgb8::srgb8_to_f32);
        for y in top.floor() as usize..end_y.ceil() as usize {
            let coverage_y = (end_y.min(y as f32 + 1.0) - top.max(y as f32)).max(0.0);
            for x in left.floor() as usize..end_x.ceil() as usize {
                let coverage_x = (end_x.min(x as f32 + 1.0) - left.max(x as f32)).max(0.0);
                let alpha = f32::from(rect.opacity) / 255.0 * coverage_x * coverage_y;
                let offset = y * stride + x * 4;
                let pixel = &mut pixmap.data_mut()[offset..offset + 4];
                if alpha == 1.0 {
                    pixel[..3].copy_from_slice(&color);
                    pixel[3] = 255;
                } else {
                    blend_pixel(pixel, linear, alpha);
                }
            }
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
    let background_pixel =
        tiny_skia::ColorU8::from_rgba(background.r(), background.g(), background.b(), alpha)
            .premultiply();
    let background = [
        background_pixel.red(),
        background_pixel.green(),
        background_pixel.blue(),
        alpha,
    ];
    if repaint {
        pixmap.pixels_mut().fill(background_pixel);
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
        rectangles(pixmap, &row.underlines, options.padding);
        let data = pixmap.data_mut();
        for text in row.texts() {
            let foreground_luminance = crate::render_core::appearance::luminance(text.color)
                * f32::from(text.opacity)
                / 255.0;
            let foreground_linear = [
                (text.color >> 16) as u8,
                (text.color >> 8) as u8,
                text.color as u8,
            ]
            .map(fast_srgb8::srgb8_to_f32);
            let mut coverage_cache = [-1.0f32; 256];
            // Most mask pixels repeat the same coverage over the same background.
            // Key by the actual destination too, so overlaps and images stay exact.
            let mut blends: [Option<([u8; 4], [u8; 4])>; 256] = [None; 256];
            for glyph in &text.buffer.glyphs {
                let physical = glyph.physical((text.x, text.y + options.baseline), 1.0);
                swash.with_pixels(
                    fonts,
                    physical.cache_key,
                    rgb(text.color),
                    |dx, dy, color, mask| {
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
                        let alpha = if mask {
                            let coverage = &mut coverage_cache[color.a() as usize];
                            if *coverage < 0.0 {
                                *coverage = crate::render_core::appearance::corrected_coverage(
                                    f32::from(color.a()) / 255.0,
                                    foreground_luminance,
                                    text.background_luminance,
                                );
                            }
                            *coverage * f32::from(text.opacity) / 255.0
                        } else {
                            f32::from(color.a()) / 255.0
                        };
                        let pixel = &mut data[offset..offset + 4];
                        if mask {
                            let cached = &mut blends[color.a() as usize];
                            if let Some((destination, output)) = cached
                                && pixel == destination
                            {
                                pixel.copy_from_slice(output);
                                return;
                            }
                            let destination: [u8; 4] = pixel.try_into().unwrap();
                            blend_pixel(pixel, foreground_linear, alpha);
                            *cached = Some((destination, <[u8; 4]>::try_from(&*pixel).unwrap()));
                        } else {
                            blend_pixel(
                                pixel,
                                [color.r(), color.g(), color.b()].map(fast_srgb8::srgb8_to_f32),
                                alpha,
                            );
                        }
                    },
                );
            }
        }
        rectangles(pixmap, &row.glyphs, options.padding);
        rectangles(pixmap, &row.decorations, options.padding);
        if let Some(over) = &scene.layers.over {
            for y in top..bottom {
                let start = (y + padding) * stride + padding * 4;
                for (target, source) in pixmap.data_mut()[start..start + layer_stride]
                    .chunks_exact_mut(4)
                    .zip(over.data()[y * layer_stride..(y + 1) * layer_stride].chunks_exact(4))
                {
                    match source[3] {
                        0 => continue,
                        255 => {
                            target.copy_from_slice(source);
                            continue;
                        }
                        _ => {}
                    }
                    let alpha = f32::from(source[3]) / 255.0;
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
