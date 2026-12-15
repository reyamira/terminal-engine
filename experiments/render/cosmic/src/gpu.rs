use crate::{
    resources::{FORMAT, GpuResources, SharedGpu, Vertex, texture},
    scene::{CELL_HEIGHT, Rectangle, Scene, SharedText, TextResources, rgb},
};
use glyphon::{Resolution, TextArea, TextBounds, TextRenderer, Viewport};
use render_common::{Result, ViewRenderer};
use std::{cell::RefCell, rc::Rc};
use terminal_engine::View;

pub struct GpuRenderer {
    resources: SharedGpu,
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    under: wgpu::Texture,
    over: wgpu::Texture,
    over_binding: wgpu::BindGroup,
    width: u32,
    height: u32,
    scene: Scene,
    viewport: Viewport,
    text_renderer: TextRenderer,
    vertices: Vec<Vertex>,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: u64,
}
impl GpuRenderer {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        Self::with_resources(
            width,
            height,
            Default::default(),
            Rc::new(RefCell::new(GpuResources::new()?)),
        )
    }
    pub(crate) fn with_resources(
        width: u32,
        height: u32,
        text: SharedText,
        resources: SharedGpu,
    ) -> Result<Self> {
        let mut shared = resources.borrow_mut();
        let GpuResources {
            device,
            queue,
            cache,
            atlas,
            image_pipeline,
            ..
        } = &mut *shared;
        let target = texture(
            device,
            width,
            height,
            "cosmic terminal texture",
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let view = target.create_view(&Default::default());
        let under = texture(
            device,
            width,
            height,
            "cosmic below-text layers",
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        );
        let over = texture(
            device,
            width,
            height,
            "cosmic above-text layers",
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let over_binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("above-text binding"),
            layout: &image_pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(
                    &over.create_view(&Default::default()),
                ),
            }],
        });
        let mut viewport = Viewport::new(device, cache);
        viewport.update(queue, Resolution { width, height });
        let text_renderer =
            TextRenderer::new(atlas, device, wgpu::MultisampleState::default(), None);
        let vertex_capacity = 256;
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal vertices"),
            size: vertex_capacity,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let device = device.clone();
        let queue = queue.clone();
        drop(shared);
        Ok(Self {
            resources,
            device,
            queue,
            texture: target,
            view,
            under,
            over,
            over_binding,
            width,
            height,
            scene: Scene::new(text),
            viewport,
            text_renderer,
            vertices: Vec::new(),
            vertex_buffer,
            vertex_capacity,
        })
    }
    /// Texture and handles remain on the shared native device; no readback is needed by consumers.
    pub fn native_texture(&self) -> &wgpu::Texture {
        &self.texture
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    pub fn texture_format(&self) -> wgpu::TextureFormat {
        FORMAT
    }
    fn append_rectangle(vertices: &mut Vec<Vertex>, rect: &Rectangle, width: u32, height: u32) {
        let left = rect.x / width as f32 * 2.0 - 1.0;
        let right = (rect.x + rect.width) / width as f32 * 2.0 - 1.0;
        let top = 1.0 - rect.y / height as f32 * 2.0;
        let bottom = 1.0 - (rect.y + rect.height) / height as f32 * 2.0;
        let color = rgb(rect.color);
        let color = [
            color.r() as f32 / 255.0,
            color.g() as f32 / 255.0,
            color.b() as f32 / 255.0,
            1.0,
        ];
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
}
impl ViewRenderer for GpuRenderer {
    fn cell_size(&self) -> (u32, u32) {
        (10, 22)
    }
    fn draw_view(&mut self, view: &mut View) -> Result<()> {
        self.scene.update(view)?;
        if self.scene.dirty.is_empty() {
            return Ok(());
        }
        let mut shared = self.resources.borrow_mut();
        let GpuResources {
            device,
            queue,
            atlas,
            pipeline,
            image_pipeline,
            ..
        } = &mut *shared;
        let mut text_resources = self.scene.resources.borrow_mut();
        for &y in &self.scene.dirty {
            for text in &self.scene.rows[y].text {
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
        self.text_renderer.prepare_with_custom(
            device,
            queue,
            fonts,
            atlas,
            &self.viewport,
            self.scene
                .dirty
                .iter()
                .flat_map(|&y| self.scene.rows[y].text.iter())
                .map(|text| TextArea {
                    buffer: empty,
                    left: text.x,
                    top: text.y,
                    scale: 1.0,
                    bounds: TextBounds {
                        left: text.x as i32,
                        top: text.y as i32,
                        right: (text.x + text.width) as i32,
                        bottom: (text.y + CELL_HEIGHT) as i32,
                    },
                    default_color: rgb(text.color),
                    custom_glyphs: text.buffer.custom.get().unwrap(),
                }),
            swash,
            |request| Some(rasters[request.id as usize].clone()),
        )?;
        self.vertices.clear();
        for &y in &self.scene.dirty {
            let row = &self.scene.rows[y];
            if self.scene.layers.under.is_none() {
                Self::append_rectangle(
                    &mut self.vertices,
                    &Rectangle {
                        x: 0.0,
                        y: y as f32 * CELL_HEIGHT,
                        width: self.width as f32,
                        height: CELL_HEIGHT,
                        color: self.scene.background,
                    },
                    self.width,
                    self.height,
                );
                for rect in &row.backgrounds {
                    Self::append_rectangle(&mut self.vertices, rect, self.width, self.height);
                }
            }
            if let Some(cursor) = &row.cursor {
                Self::append_rectangle(&mut self.vertices, cursor, self.width, self.height);
            }
        }
        let background_end = self.vertices.len() as u32;
        for &y in &self.scene.dirty {
            for rect in &self.scene.rows[y].decorations {
                Self::append_rectangle(&mut self.vertices, rect, self.width, self.height);
            }
        }
        let decoration_end = self.vertices.len() as u32;
        if self.scene.layers.over.is_some() {
            for uv in [
                [0.0, 0.0],
                [0.0, 1.0],
                [1.0, 0.0],
                [1.0, 0.0],
                [0.0, 1.0],
                [1.0, 1.0],
            ] {
                self.vertices.push(Vertex {
                    position: [uv[0] * 2.0 - 1.0, 1.0 - uv[1] * 2.0],
                    color: [uv[0], uv[1], 0.0, 1.0],
                });
            }
        }
        let bytes = bytemuck::cast_slice(&self.vertices);
        if bytes.len() as u64 > self.vertex_capacity {
            self.vertex_capacity = (bytes.len() as u64).next_power_of_two();
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("terminal vertices"),
                size: self.vertex_capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(&self.vertex_buffer, 0, bytes);
        if self.scene.layers_changed {
            for (pixmap, target) in [
                (&self.scene.layers.under, &self.under),
                (&self.scene.layers.over, &self.over),
            ] {
                if let Some(pixmap) = pixmap {
                    queue.write_texture(
                        target.as_image_copy(),
                        pixmap.data(),
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(self.width * 4),
                            rows_per_image: Some(self.height),
                        },
                        target.size(),
                    );
                }
            }
        }
        let mut encoder = device.create_command_encoder(&Default::default());
        if self.scene.layers.under.is_some() {
            for &y in &self.scene.dirty {
                let top = y as u32 * CELL_HEIGHT as u32;
                if top >= self.height {
                    continue;
                }
                let origin = wgpu::Origin3d { x: 0, y: top, z: 0 };
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        origin,
                        ..self.under.as_image_copy()
                    },
                    wgpu::TexelCopyTextureInfo {
                        origin,
                        ..self.texture.as_image_copy()
                    },
                    wgpu::Extent3d {
                        width: self.width,
                        height: (CELL_HEIGHT as u32).min(self.height - top),
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cosmic retained rows"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(0..background_end, 0..1);
            self.text_renderer
                .render(atlas, &self.viewport, &mut pass)?;
            pass.set_pipeline(pipeline);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(background_end..decoration_end, 0..1);
            if self.scene.layers.over.is_some() {
                pass.set_pipeline(image_pipeline);
                pass.set_bind_group(0, &self.over_binding, &[]);
                for &y in &self.scene.dirty {
                    let top = y as u32 * CELL_HEIGHT as u32;
                    if top < self.height {
                        pass.set_scissor_rect(
                            0,
                            top,
                            self.width,
                            (CELL_HEIGHT as u32).min(self.height - top),
                        );
                        pass.draw(decoration_end..self.vertices.len() as u32, 0..1);
                    }
                }
            }
        }
        queue.submit([encoder.finish()]);
        atlas.trim();
        Ok(())
    }
    fn read(&mut self) -> Result<Vec<u8>> {
        read_texture(&self.device, &self.queue, &self.texture)
    }
}

pub(crate) fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
) -> Result<Vec<u8>> {
    let width = texture.width();
    let height = texture.height();
    let stride = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("cosmic GPU readback"),
        size: stride as u64 * height as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(height),
            },
        },
        texture.size(),
    );
    let submission = queue.submit([encoder.finish()]);
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: None,
    })?;
    receiver.recv()??;
    let mapped = buffer.slice(..).get_mapped_range()?;
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for row in mapped.chunks(stride as usize) {
        rgba.extend_from_slice(&row[..width as usize * 4]);
    }
    drop(mapped);
    buffer.unmap();
    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_engine::{Session, SessionOptions};
    #[test]
    fn native_texture_consumer_copies_on_the_existing_device() -> Result<()> {
        let mut session = Session::replay(SessionOptions {
            columns: 16,
            rows: 3,
            cell_width: 10,
            cell_height: 22,
            shell_integration: false,
            ..Default::default()
        })?;
        session.feed(b"\x1b[?25l\x1b[41mGPU consumer\x1b[0m")?;
        let mut view = session.view()?;
        let mut renderer = GpuRenderer::new(160, 66)?;
        renderer.draw_view(&mut view)?;
        let consumer = texture(
            renderer.device(),
            160,
            66,
            "independent compositor consumer",
            wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let mut encoder = renderer
            .device()
            .create_command_encoder(&Default::default());
        encoder.copy_texture_to_texture(
            renderer.native_texture().as_image_copy(),
            consumer.as_image_copy(),
            consumer.size(),
        );
        renderer.queue().submit([encoder.finish()]);
        let consumed = read_texture(renderer.device(), renderer.queue(), &consumer)?;
        assert_eq!(consumed, renderer.read()?);
        assert!(
            consumed
                .chunks_exact(4)
                .any(|pixel| pixel[0] > pixel[1] + 30)
        );
        Ok(())
    }
}
