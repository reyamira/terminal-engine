//! Retained application graphics below and above terminal cells.
use super::resources::{PAINT_FORMAT, pipeline, validate_texture};
use super::{GpuRenderer, Result, invalid};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HostLayer {
    Below,
    Above,
}

struct Layer {
    texture: wgpu::Texture,
    binding: wgpu::BindGroup,
}

/// The host draws into these textures whenever it wants. Terminal updates reuse
/// them, so a changed row needs no new host commands.
#[derive(Default)]
pub(super) struct HostLayers {
    below: Option<Layer>,
    above: Option<Layer>,
    pipeline: Option<wgpu::RenderPipeline>,
    changed: bool,
}

impl HostLayers {
    fn get(&self, layer: HostLayer) -> Option<&Layer> {
        match layer {
            HostLayer::Below => self.below.as_ref(),
            HostLayer::Above => self.above.as_ref(),
        }
    }

    pub(super) fn has(&self, layer: HostLayer) -> bool {
        self.get(layer).is_some()
    }

    pub(super) fn changed(&self) -> bool {
        self.changed
    }

    pub(super) fn mark_drawn(&mut self) {
        self.changed = false;
    }

    pub(super) fn detach(&mut self) {
        self.below = None;
        self.above = None;
        self.changed = true;
    }

    pub(super) fn validate(&self, output: &wgpu::Texture) -> Result<()> {
        for layer in [&self.below, &self.above].into_iter().flatten() {
            if layer.texture.size() != output.size() {
                return Err(invalid(
                    "host layers must match the terminal output size; replace them after a resize",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn texture_bytes(&self) -> u64 {
        [&self.below, &self.above]
            .into_iter()
            .flatten()
            .map(|layer| u64::from(layer.texture.width()) * u64::from(layer.texture.height()) * 4)
            .sum()
    }
}

impl GpuRenderer {
    /// Composite application graphics below and above the terminal's cells and images.
    ///
    /// Each texture must be `Rgba8Unorm` with an `Rgba8UnormSrgb` view format and
    /// `TEXTURE_BINDING` usage, have the exact output size, and belong to this
    /// renderer's device. Draw into it through the sRGB view. Contents are
    /// linear-premultiplied; transparent pixels show the terminal. Postprocessing
    /// applies to the combined result.
    ///
    /// Cells with the default background show the lower layer. Submit drawing
    /// commands before this renderer's next submission, on the same queue. Encoders
    /// can differ. Call [`Self::host_layers_changed`] after drawing again.
    /// Terminal updates redraw only their own rows and reuse unchanged layers.
    pub fn set_host_layers(
        &mut self,
        below: Option<wgpu::Texture>,
        above: Option<wgpu::Texture>,
    ) -> Result<()> {
        for texture in [&below, &above].into_iter().flatten() {
            validate_texture(
                texture,
                texture.width(),
                texture.height(),
                wgpu::TextureUsages::TEXTURE_BINDING,
            )?;
            if texture.format() != super::resources::FORMAT {
                return Err(invalid("host layer format must be Rgba8Unorm"));
            }
        }
        if below.is_none() && above.is_none() {
            self.layers.pipeline = None;
        } else if self.layers.pipeline.is_none() {
            self.layers.pipeline = Some(pipeline(
                &self.device,
                include_str!("shaders/layer.wgsl"),
                PAINT_FORMAT,
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                false,
            ));
        }
        let bind = |texture: wgpu::Texture| Layer {
            binding: self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("host layer"),
                layout: &self
                    .layers
                    .pipeline
                    .as_ref()
                    .unwrap()
                    .get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture.create_view(
                        &wgpu::TextureViewDescriptor {
                            format: Some(PAINT_FORMAT),
                            ..Default::default()
                        },
                    )),
                }],
            }),
            texture,
        };
        let (below, above) = (below.map(bind), above.map(bind));
        self.layers.below = below;
        self.layers.above = above;
        self.layers.changed = true;
        Ok(())
    }

    /// Redraw the complete output on the next update, because layer pixels changed.
    pub fn host_layers_changed(&mut self) {
        self.layers.changed = true;
    }

    pub(super) fn encode_host_layer(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        layer: HostLayer,
        full: bool,
    ) {
        let Some(layer) = self.layers.get(layer) else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("host layer"),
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
        pass.set_pipeline(self.layers.pipeline.as_ref().unwrap());
        pass.set_bind_group(0, &layer.binding, &[]);
        if full {
            pass.draw(0..3, 0..1);
            return;
        }
        // Unchanged rows already contain both layers; blending again would darken them.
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wgpu_renderer::{
        GpuResources, PostprocessShader, Readback, RenderOptions, resources::FORMAT,
        tests::native_device,
    };
    use crate::{Session, SessionOptions};

    fn solid(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: wgpu::Extent3d,
        half: bool,
    ) -> wgpu::Texture {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[PAINT_FORMAT],
        });
        let pixels: Vec<u8> = (0..size.width * size.height)
            .flat_map(|at| match (half, at % size.width < size.width / 2) {
                (false, _) => [200, 40, 20, 255],
                (true, true) => [0, 0, 90, 128],
                (true, false) => [0; 4],
            })
            .collect();
        queue.write_texture(
            texture.as_image_copy(),
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.width * 4),
                rows_per_image: None,
            },
            size,
        );
        texture
    }

    #[test]
    fn hardware_layers_match_a_full_redraw_after_partial_updates() -> Result<()> {
        let (device, queue) = native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let mut session = Session::replay(SessionOptions {
            columns: 12,
            rows: 5,
            ..Default::default()
        })?;
        session.feed(b"\x1b[?25l\x1b[2;2H\x1b[42mcell\x1b[0m text")?;
        let options = RenderOptions {
            padding: 3,
            ..Default::default()
        };
        let (width, height) = options.dimensions(12, 5)?;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let below = solid(&device, &queue, size, false);
        let above = solid(&device, &queue, size, true);
        let mut readback = Readback::new(&device, width, height)?;
        let mut incremental = resources.renderer(options.clone())?;
        incremental.set_host_layers(Some(below.clone()), Some(above.clone()))?;
        incremental.render(&mut session)?;
        let first = readback.read(&device, &queue, incremental.native_texture())?;
        // The right half of a corner shows only the lower layer, including padding.
        assert_eq!(
            &first[(width as usize - 1) * 4..width as usize * 4],
            [200, 40, 20, 255]
        );
        for step in 0..4 {
            session.feed(format!("\x1b[{};3Hrow {step}", step + 1).as_bytes())?;
            incremental.render(&mut session)?;
        }
        // The cursor also leaves its previous row.
        assert!(
            incremental.scene.dirty.len() <= 2,
            "other rows stay retained"
        );
        let mut fresh = resources.renderer(options.clone())?;
        fresh.set_host_layers(Some(below.clone()), Some(above))?;
        fresh.render(&mut session)?;
        let expected = readback.read(&device, &queue, fresh.native_texture())?;
        assert_eq!(
            readback.read(&device, &queue, incremental.native_texture())?,
            expected
        );
        assert_ne!(expected, first);

        // Effects cover the layers. A wrong size fails without losing the output.
        let prepared = incremental.prepare_postprocess_shaders(&[PostprocessShader::new(
            "fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> { return vec4<f32>(color.bgr, color.a); }",
        )])?;
        // Preparation does not borrow the renderer, so drawing can continue.
        incremental.render(&mut session)?;
        incremental.install_postprocess(pollster::block_on(prepared)?)?;
        incremental.render(&mut session)?;
        let effected = readback.read(&device, &queue, incremental.native_texture())?;
        assert!(
            effected
                .chunks_exact(4)
                .zip(expected.chunks_exact(4))
                .all(|(a, b)| [a[2], a[1], a[0]] == b[..3])
        );
        session.resize(14, 5, 10, 22)?;
        assert!(incremental.render(&mut session).is_err());
        incremental.set_host_layers(None, None)?;
        incremental.render(&mut session)?;
        assert_eq!(incremental.native_texture().width(), width + 20);

        // Reconfiguration keeps effects and matches a new renderer.
        let larger = RenderOptions {
            font_size: 24.0,
            cell_width: 15,
            cell_height: 33,
            baseline: 24.0,
            ..options
        };
        incremental.reconfigure(larger.clone(), None)?;
        incremental.install_postprocess(pollster::block_on(
            incremental.prepare_postprocess_shaders(&[])?,
        )?)?;
        incremental.render(&mut session)?;
        let mut fresh = resources.renderer(larger)?;
        fresh.render(&mut session)?;
        let (width, height) = (
            fresh.native_texture().width(),
            fresh.native_texture().height(),
        );
        let mut readback = Readback::new(&device, width, height)?;
        assert_eq!(
            readback.read(&device, &queue, incremental.native_texture())?,
            readback.read(&device, &queue, fresh.native_texture())?
        );
        Ok(())
    }
}
