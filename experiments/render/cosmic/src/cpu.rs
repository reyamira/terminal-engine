use crate::scene::{CELL_HEIGHT, Scene, rgb};
use cosmic_text::SwashCache;
use render_common::{Renderer, Result};
use terminal_engine::Frame;
use tiny_skia::{Paint, Pixmap, Rect, Transform};

pub struct CpuRenderer {
    scene: Scene,
    cache: SwashCache,
    pixmap: Pixmap,
    image: Pixmap,
}

impl CpuRenderer {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let mut image = Pixmap::new(2, 2).ok_or("invalid image size")?;
        image.data_mut().copy_from_slice(&render_common::KITTY);
        Ok(Self {
            scene: Scene::new(),
            cache: SwashCache::new(),
            pixmap: Pixmap::new(width, height).ok_or("invalid pixmap size")?,
            image,
        })
    }
}

fn rectangles(pixmap: &mut Pixmap, rectangles: &[crate::scene::Rectangle]) {
    for rect in rectangles {
        let mut paint = Paint::default();
        paint.set_color_rgba8(
            (rect.color >> 16) as u8,
            (rect.color >> 8) as u8,
            rect.color as u8,
            255,
        );
        if let Some(bounds) = Rect::from_xywh(rect.x, rect.y, rect.width, rect.height) {
            pixmap.fill_rect(bounds, &paint, Transform::identity(), None);
        }
    }
}

impl Renderer for CpuRenderer {
    fn draw(&mut self, frame: &Frame) -> Result<()> {
        self.scene.update(frame);
        let color = rgb(frame.background);
        self.pixmap.fill(tiny_skia::Color::from_rgba8(
            color.r(),
            color.g(),
            color.b(),
            255,
        ));
        rectangles(&mut self.pixmap, &self.scene.backgrounds);
        let width = self.pixmap.width() as i32;
        let height = self.pixmap.height() as i32;
        let data = self.pixmap.data_mut();
        for text in &self.scene.text {
            let buffer = &self.scene.buffers[text.buffer];
            for run in buffer.layout_runs() {
                for glyph in run.glyphs {
                    let physical = glyph.physical((text.x, text.y + 16.0), 1.0);
                    self.cache.with_pixels(
                        &mut self.scene.fonts,
                        physical.cache_key,
                        rgb(text.color),
                        |dx, dy, color| {
                            let x = physical.x + dx;
                            let y = physical.y + dy;
                            if x < text.x as i32
                                || x >= (text.x + text.width) as i32
                                || y < text.y as i32
                                || y >= (text.y + CELL_HEIGHT) as i32
                                || x < 0
                                || x >= width
                                || y < 0
                                || y >= height
                            {
                                return;
                            }
                            let offset = ((y * width + x) * 4) as usize;
                            let alpha = color.a() as u32;
                            for (channel, source) in
                                [color.r(), color.g(), color.b()].into_iter().enumerate()
                            {
                                data[offset + channel] = ((source as u32 * alpha
                                    + data[offset + channel] as u32 * (255 - alpha)
                                    + 127)
                                    / 255)
                                    as u8;
                            }
                        },
                    );
                }
            }
        }
        rectangles(&mut self.pixmap, &self.scene.decorations);
        for placement in &frame.placements {
            let transform = Transform::from_row(
                placement.width as f32 / 2.0,
                0.0,
                0.0,
                placement.height as f32 / 2.0,
                placement.column as f32 * 10.0 + placement.offset_x as f32,
                placement.row as f32 * 22.0 + placement.offset_y as f32,
            );
            self.pixmap.draw_pixmap(
                0,
                0,
                self.image.as_ref(),
                &tiny_skia::PixmapPaint {
                    quality: tiny_skia::FilterQuality::Nearest,
                    ..Default::default()
                },
                transform,
                None,
            );
        }
        Ok(())
    }

    fn rgba(&mut self) -> Result<Vec<u8>> {
        Ok(self.pixmap.data().to_vec())
    }
}
