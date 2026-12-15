use crate::scene::{CELL_HEIGHT, Scene, SharedText, TextResources, rgb};
use render_common::{Result, ViewRenderer};
use terminal_engine::View;
use tiny_skia::{Paint, Pixmap, Rect, Transform};

pub struct CpuRenderer {
    scene: Scene,
    pixmap: Pixmap,
}
impl CpuRenderer {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        Self::with_resources(width, height, Default::default())
    }
    pub(crate) fn with_resources(width: u32, height: u32, resources: SharedText) -> Result<Self> {
        Ok(Self {
            scene: Scene::new(resources),
            pixmap: Pixmap::new(width, height).ok_or("invalid pixmap size")?,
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
impl ViewRenderer for CpuRenderer {
    fn cell_size(&self) -> (u32, u32) {
        (10, 22)
    }
    fn draw_view(&mut self, view: &mut View) -> Result<()> {
        self.scene.update(view)?;
        let width = self.pixmap.width() as i32;
        let height = self.pixmap.height() as i32;
        let stride = width as usize * 4;
        let mut shared = self.scene.resources.borrow_mut();
        let TextResources { fonts, swash, .. } = &mut *shared;
        for &y in &self.scene.dirty {
            let top = (y * CELL_HEIGHT as usize).min(height as usize);
            let bottom = (top + CELL_HEIGHT as usize).min(height as usize);
            if let Some(under) = &self.scene.layers.under {
                self.pixmap.data_mut()[top * stride..bottom * stride]
                    .copy_from_slice(&under.data()[top * stride..bottom * stride]);
            } else {
                let color = rgb(self.scene.background);
                for pixel in
                    self.pixmap.data_mut()[top * stride..bottom * stride].chunks_exact_mut(4)
                {
                    pixel.copy_from_slice(&[color.r(), color.g(), color.b(), 255]);
                }
                rectangles(&mut self.pixmap, &self.scene.rows[y].backgrounds);
            }
            let row = &self.scene.rows[y];
            if let Some(cursor) = &row.cursor {
                rectangles(&mut self.pixmap, std::slice::from_ref(cursor));
            }
            let data = self.pixmap.data_mut();
            for text in &row.text {
                for glyph in &text.buffer.glyphs {
                    let physical = glyph.physical((text.x, text.y + 16.0), 1.0);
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
            rectangles(&mut self.pixmap, &row.decorations);
            if let Some(over) = &self.scene.layers.over {
                for (target, source) in self.pixmap.data_mut()[top * stride..bottom * stride]
                    .chunks_exact_mut(4)
                    .zip(over.data()[top * stride..bottom * stride].chunks_exact(4))
                {
                    let alpha = source[3] as u32;
                    for channel in 0..3 {
                        target[channel] = (source[channel] as u32
                            + (target[channel] as u32 * (255 - alpha) + 127) / 255)
                            .min(255) as u8;
                    }
                }
            }
        }
        Ok(())
    }
    fn read(&mut self) -> Result<Vec<u8>> {
        Ok(self.pixmap.data().to_vec())
    }
}
