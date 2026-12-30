use super::resources::{Resources, Vertex, texture, validate_texture};
use super::targets::TARGET_USAGE;
use super::{GpuRenderer, Result, Source, gpu_error, images};
use crate::render_core::{Rectangle, TextResources, rgb};
use crate::{Error, ErrorKind};
use glyphon::{Resolution, TextArea, TextBounds};

/// Vertices that each rectangle appends.
pub(super) const RECTANGLE_VERTICES: u32 = 6;

impl GpuRenderer {
    fn clear(&self, encoder: &mut wgpu::CommandEncoder, background: u32) {
        let color = rgb(background);
        let alpha = f64::from(self.scene.options.appearance.background_alpha()) / 255.0;
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(fast_srgb8::srgb8_to_f32(color.r())) * alpha,
                        g: f64::from(fast_srgb8::srgb8_to_f32(color.g())) * alpha,
                        b: f64::from(fast_srgb8::srgb8_to_f32(color.b())) * alpha,
                        a: alpha,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }

    fn row_pass<'a>(&self, encoder: &'a mut wgpu::CommandEncoder) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal retained rows"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        })
    }

    /// Draw a full-target triangle inside each run of dirty rows. Padding is excluded.
    pub(super) fn draw_dirty_rows(&self, pass: &mut wgpu::RenderPass<'_>) {
        let options = &self.scene.options;
        for rows in self.scene.dirty.chunk_by(|a, b| a + 1 == *b) {
            pass.set_scissor_rect(
                options.padding,
                options.padding + rows[0] as u32 * options.cell_height,
                self.texture.width() - 2 * options.padding,
                rows.len() as u32 * options.cell_height,
            );
            pass.draw(0..3, 0..1);
        }
    }

    pub(super) fn vertex_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal vertices"),
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn append_rectangle(
        vertices: &mut Vec<Vertex>,
        rect: &Rectangle,
        width: u32,
        height: u32,
        padding: f32,
    ) {
        let left = (rect.x + padding) / width as f32 * 2.0 - 1.0;
        let right = (rect.x + rect.width + padding) / width as f32 * 2.0 - 1.0;
        let top = 1.0 - (rect.y + padding) / height as f32 * 2.0;
        let bottom = 1.0 - (rect.y + rect.height + padding) / height as f32 * 2.0;
        let color = rgb(rect.color);
        let color = [color.r(), color.g(), color.b(), rect.opacity];
        for position in [
            [left, top],
            [left, bottom],
            [right, top],
            [right, top],
            [left, bottom],
            [right, bottom],
        ] {
            vertices.push(Vertex { position, color });
        }
    }

    fn update_output_hold(&mut self, source: &mut Source<'_>) -> Result<bool> {
        if !self.scene.sync.same_source(source) {
            self.invalidate();
        }
        self.scene.hold(source)
    }

    /// Refresh the live session's hold and its original timeout without drawing.
    #[cfg(target_arch = "wasm32")]
    pub fn output_held(&mut self, session: &mut crate::Session) -> Result<bool> {
        self.update_output_hold(&mut Source::Session(session))
    }

    pub(super) fn encode_inner(
        &mut self,
        source: Source<'_>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<()> {
        let mut source = source;
        let held = self.update_output_hold(&mut source)?;
        if held && (self.targets_evicted || !self.clear_target) {
            return Ok(());
        }
        let frame = source.frame()?;
        let (width, height) = self.scene.options.dimensions(frame.columns, frame.rows)?;
        Self::check_dimensions(&self.device, width, height)?;
        if self.external_target {
            validate_texture(&self.texture, width, height, TARGET_USAGE)?;
        }
        let padding = self.scene.options.padding;
        let viewport_width = width - padding * 2;
        if !self.external_target
            && (self.texture.width() != width || self.texture.height() != height)
        {
            let target = texture(&self.device, width, height, "terminal output", TARGET_USAGE);
            self.install_output(target, false);
        }
        let previous = self.previous_output.take();
        if held {
            if let Some(previous) = previous.filter(|old| old.size() == self.texture.size()) {
                if previous != self.texture {
                    encoder.copy_texture_to_texture(
                        previous.as_image_copy(),
                        self.texture.as_image_copy(),
                        previous.size(),
                    );
                }
            } else {
                self.clear(encoder, frame.background);
                self.resolve_paint(encoder);
            }
            self.presentation_damage.record(
                width,
                height,
                padding,
                self.scene.options.cell_height,
                &[],
                true,
            );
            self.clear_target = false;
            return Ok(());
        }
        self.prepare_cache_budget()?;
        let changed =
            self.images
                .update(&mut source, &self.scene.options, &self.device, &self.queue)?;
        let _measurement = self
            .performance
            .start(super::performance::Stage::Composition);
        self.performance
            .update(|stats| stats.composition_updates += 1);
        self.scene.update_layers(&mut source, Some(changed))?;
        let mut shared = self.resources.0.borrow_mut();
        self.viewport
            .update(&shared.queue, Resolution { width, height });
        self.layers.validate(&self.texture)?;
        if self.clear_target
            || self.effects.active()
            || self.layers.changed()
            || self.coverage.pending()
            || (!self.scene.dirty.is_empty()
                && self.scene.options.appearance.background_alpha() != 255)
        {
            self.scene.dirty.clear();
            self.scene.dirty.extend(0..self.scene.rows.len());
        }
        self.performance
            .update(|stats| stats.dirty_rows += self.scene.dirty.len() as u64);
        if self.scene.dirty.is_empty() {
            return Ok(());
        }
        let mut group = self.text_group.borrow_mut();
        shared.prepare_atlas(&mut group);
        let Resources { device, queue, .. } = &mut *shared;
        let atlas = &mut group.atlas;
        let mut text_resources = self.scene.resources.borrow_mut();
        for &y in &self.scene.dirty {
            for text in self.scene.rows[y].texts() {
                text_resources.prepare_custom(&text.buffer)?;
            }
        }
        let TextResources {
            fonts,
            empty,
            swash,
            rasters,
            ..
        } = &mut *text_resources;
        let cell_height = self.scene.options.cell_height;
        let pad = padding as f32;
        self.text_renderer
            .prepare_with_custom(
                device,
                queue,
                fonts,
                atlas,
                &self.viewport,
                self.scene
                    .dirty
                    .iter()
                    .flat_map(|&y| self.scene.rows[y].text.iter())
                    // Glyph coverage omits this area, so it must stay last.
                    .chain(
                        self.scene
                            .dirty
                            .iter()
                            .filter_map(|&y| self.scene.rows[y].cursor_text.as_ref()),
                    )
                    .map(|text| TextArea {
                        buffer: empty,
                        left: text.x + pad,
                        top: text.y + pad,
                        scale: 1.0,
                        bounds: TextBounds {
                            left: (text.x + pad) as i32,
                            top: (text.y + pad) as i32,
                            right: (text.x + text.width + pad) as i32,
                            bottom: (text.y + cell_height as f32 + pad) as i32,
                        },
                        default_color: cosmic_text::Color::rgba(
                            (text.color >> 16) as u8,
                            (text.color >> 8) as u8,
                            text.color as u8,
                            text.opacity,
                        ),
                        custom_glyphs: text.buffer.custom.get().unwrap(),
                        background_luminance: text.background_luminance,
                    }),
                swash,
                |request| Some(rasters[request.id as usize].clone()),
            )
            .map_err(gpu_error)?;
        self.vertices.clear();
        let full = self.scene.dirty.len() == self.scene.rows.len();
        if !full && self.scene.background_layer.pixels.is_none() {
            for &y in &self.scene.dirty {
                Self::append_rectangle(
                    &mut self.vertices,
                    &Rectangle {
                        x: 0.0,
                        y: y as f32 * cell_height as f32,
                        width: viewport_width as f32,
                        height: cell_height as f32,
                        color: self.scene.background,
                        opacity: 255,
                    },
                    width,
                    height,
                    pad,
                );
            }
        }
        let base_end = self.vertices.len() as u32;
        for &y in &self.scene.dirty {
            let row = &self.scene.rows[y];
            for rect in &row.backgrounds {
                Self::append_rectangle(&mut self.vertices, rect, width, height, pad);
            }
        }
        let cells_end = self.vertices.len() as u32;
        for &y in &self.scene.dirty {
            let row = &self.scene.rows[y];
            if let Some(cursor) = &row.cursor {
                Self::append_rectangle(&mut self.vertices, cursor, width, height, pad);
            }
        }
        for &y in &self.scene.dirty {
            for rect in &self.scene.rows[y].underlines {
                Self::append_rectangle(&mut self.vertices, rect, width, height, pad);
            }
        }
        let underline_end = self.vertices.len() as u32;
        // A thick decoration can reach the next row, whose glyphs must cover it.
        for &y in &self.scene.dirty {
            let row = &self.scene.rows[y];
            for rect in row.glyphs.iter().chain(&row.decorations) {
                Self::append_rectangle(&mut self.vertices, rect, width, height, pad);
            }
        }
        let decoration_end = self.vertices.len() as u32;
        let bytes = bytemuck::cast_slice(&self.vertices);
        if bytes.len() as u64 > device.limits().max_buffer_size {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "terminal vertex buffer exceeds GPU limit",
            ));
        }
        if bytes.len() as u64 > self.vertex_capacity {
            self.vertex_capacity = (bytes.len() as u64)
                .next_power_of_two()
                .min(device.limits().max_buffer_size);
            self.vertex_buffer = Self::vertex_buffer(device, self.vertex_capacity);
        }
        if !bytes.is_empty() {
            queue.write_buffer(&self.vertex_buffer, 0, bytes);
        }
        drop(text_resources);
        drop(group);
        drop(shared);
        if full {
            self.clear(encoder, self.scene.background);
        }
        self.encode_background(encoder)?;
        // Only split the ordinary text pass when an image interrupts paint order.
        let mut start = 0;
        if self.layers.has(super::layers::HostLayer::Below) {
            if base_end != 0 {
                let shared = self.resources.0.borrow();
                let mut pass = self.row_pass(encoder);
                pass.set_pipeline(&shared.rectangles);
                pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
                pass.draw(0..base_end, 0..1);
            }
            self.encode_host_layer(encoder, super::layers::HostLayer::Below, full);
            start = base_end;
        }
        for (layer, end) in [
            (images::Layer::BelowBackground, base_end),
            (images::Layer::BelowText, cells_end),
        ] {
            if self.images.has_layer(layer) {
                if start < end {
                    let shared = self.resources.0.borrow();
                    let mut pass = self.row_pass(encoder);
                    pass.set_pipeline(&shared.rectangles);
                    pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
                    pass.draw(start..end, 0..1);
                }
                self.encode_native_images(encoder, layer)?;
                start = end;
            }
        }
        {
            let shared = self.resources.0.borrow();
            let group = self.text_group.borrow();
            let rectangles = &shared.rectangles;
            let atlas = &group.atlas;
            let mut pass = self.row_pass(encoder);
            pass.set_pipeline(rectangles);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(start..underline_end, 0..1);
            self.text_renderer
                .render(atlas, &self.viewport, &mut pass)
                .map_err(gpu_error)?;
            pass.set_pipeline(rectangles);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(underline_end..decoration_end, 0..1);
        }
        self.encode_native_images(encoder, images::Layer::AboveText)?;
        self.encode_host_layer(encoder, super::layers::HostLayer::Above, full);
        self.resolve_paint(encoder);
        self.encode_effects(encoder)?;
        self.encode_glyph_coverage(encoder, full, underline_end);
        self.presentation_damage.record(
            width,
            height,
            padding,
            cell_height,
            &self.scene.dirty,
            self.clear_target || self.scene.dirty.len() == self.scene.rows.len(),
        );
        self.clear_target = false;
        self.targets_evicted = false;
        self.layers.mark_drawn();
        Ok(())
    }
}
