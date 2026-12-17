use super::{
    DamageSpans, Draw, GpuRenderer, Layer, PAINT_FORMAT, Rect, Result, Snapshot, batch_end, texture,
};

impl GpuRenderer {
    pub(in super::super) fn encode_native_images(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        layer: Layer,
    ) -> Result<()> {
        if !self.images.has_layer(layer) || self.scene.dirty.is_empty() {
            return Ok(());
        }
        let width = self.paint_texture.width();
        let height = self.paint_texture.height();
        let options = &self.scene.options;
        let spans = DamageSpans::new(&self.scene.dirty, options.cell_height, options.padding);
        self.images.draws.clear();
        for (index, placement) in self.images.placements.iter().enumerate() {
            if placement.layer != layer.name() {
                continue;
            }
            if let Some(rect) = Rect::placement(
                placement,
                (options.cell_width, options.cell_height),
                (width, height),
                options.padding,
            )
            .filter(|rect| spans.clone().any(|span| rect.clip_y(span).is_some()))
            {
                self.images.draws.push(Draw {
                    index,
                    rect,
                    opaque: self.images.textures[&placement.image_id].opaque,
                });
            }
        }
        if self.images.draws.is_empty() {
            return Ok(());
        }
        if self.images.draws.iter().any(|draw| !draw.opaque)
            && self
                .images
                .snapshot
                .as_ref()
                .is_none_or(|s| s.texture.width() != width || s.texture.height() != height)
        {
            let target = texture(
                &self.device,
                width,
                height,
                "Kitty destination snapshot",
                wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            );
            let binding = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Kitty destination binding"),
                layout: &self.images.pipeline.get_bind_group_layout(1),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&target.create_view(
                        &wgpu::TextureViewDescriptor {
                            format: Some(PAINT_FORMAT),
                            ..Default::default()
                        },
                    )),
                }],
            });
            self.images.snapshot = Some(Snapshot {
                texture: target,
                binding,
            });
        }
        let snapshot = self.images.snapshot.as_ref();
        let mut start = 0;
        while start < self.images.draws.len() {
            let end = batch_end(&self.images.draws, start);
            let batch = &self.images.draws[start..end];
            // Each destination-dependent draw must see all earlier overlapping draws.
            // Independent placements can share snapshots and one render pass.
            for draw in batch.iter().filter(|draw| !draw.opaque) {
                for rect in spans.clone().filter_map(|span| draw.rect.clip_y(span)) {
                    let origin = wgpu::Origin3d {
                        x: rect.x0,
                        y: rect.y0,
                        z: 0,
                    };
                    encoder.copy_texture_to_texture(
                        wgpu::TexelCopyTextureInfo {
                            origin,
                            ..self.paint_texture.as_image_copy()
                        },
                        wgpu::TexelCopyTextureInfo {
                            origin,
                            ..snapshot.unwrap().texture.as_image_copy()
                        },
                        wgpu::Extent3d {
                            width: rect.x1 - rect.x0,
                            height: rect.y1 - rect.y0,
                            depth_or_array_layers: 1,
                        },
                    );
                }
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("native Kitty composition"),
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
            });
            pass.set_vertex_buffer(0, self.images.buffer.slice(..));
            let mut previous_pipeline = None;
            let mut previous_image = None;
            for draw in batch {
                if previous_pipeline != Some(draw.opaque) {
                    pass.set_pipeline(if draw.opaque {
                        &self.images.opaque_pipeline
                    } else {
                        &self.images.pipeline
                    });
                    if !draw.opaque {
                        pass.set_bind_group(1, &snapshot.unwrap().binding, &[]);
                    }
                    previous_pipeline = Some(draw.opaque);
                }
                let placement = &self.images.placements[draw.index];
                if previous_image != Some(placement.image_id) {
                    pass.set_bind_group(0, &self.images.textures[&placement.image_id].binding, &[]);
                    previous_image = Some(placement.image_id);
                }
                for rect in spans.clone().filter_map(|span| draw.rect.clip_y(span)) {
                    pass.set_scissor_rect(rect.x0, rect.y0, rect.x1 - rect.x0, rect.y1 - rect.y0);
                    pass.draw(draw.index as u32 * 6..(draw.index as u32 + 1) * 6, 0..1);
                }
            }
            start = end;
        }
        Ok(())
    }
}
