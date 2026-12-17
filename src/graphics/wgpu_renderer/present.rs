use super::resources::{Resources, validate_texture};
use super::*;

impl GpuRenderer {
    /// Encode presentation into an exact-size RGBA/BGRA Unorm or sRGB texture.
    ///
    /// The target requires RENDER_ATTACHMENT, or COPY_DST for RGBA formats.
    /// Submit this encoder after any encoded terminal update. No readback occurs.
    /// sRGB targets receive a transfer-correct conversion, preserving byte colors.
    pub fn encode_present(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
    ) -> Result<()> {
        self.encode_present_regions(
            encoder,
            target,
            [damage::DamageRect {
                x: 0,
                y: 0,
                width: self.texture.width(),
                height: self.texture.height(),
            }]
            .into_iter(),
        )
    }

    pub(super) fn validate_presentation_target(&self, target: &wgpu::Texture) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        let copy = target.format().remove_srgb_suffix() == FORMAT
            && target.usage().contains(wgpu::TextureUsages::COPY_DST);
        validate_texture(
            target,
            self.texture.width(),
            self.texture.height(),
            if copy {
                wgpu::TextureUsages::COPY_DST
            } else {
                wgpu::TextureUsages::RENDER_ATTACHMENT
            },
        )?;
        if !matches!(
            target.format(),
            wgpu::TextureFormat::Rgba8Unorm
                | wgpu::TextureFormat::Bgra8Unorm
                | wgpu::TextureFormat::Rgba8UnormSrgb
                | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "unsupported GPU presentation format",
            ));
        }
        if target == &self.texture {
            return Err(invalid(
                "presentation target must differ from the terminal texture",
            ));
        }
        Ok(())
    }

    pub(super) fn encode_present_regions(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
        regions: impl Iterator<Item = damage::DamageRect> + Clone,
    ) -> Result<()> {
        self.validate_presentation_target(target)?;
        if regions.clone().next().is_none() {
            return Ok(());
        }
        if target.format().remove_srgb_suffix() == FORMAT
            && target.usage().contains(wgpu::TextureUsages::COPY_DST)
        {
            for region in regions {
                let origin = wgpu::Origin3d {
                    x: region.x,
                    y: region.y,
                    z: 0,
                };
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        origin,
                        ..self.texture.as_image_copy()
                    },
                    wgpu::TexelCopyTextureInfo {
                        origin,
                        ..target.as_image_copy()
                    },
                    wgpu::Extent3d {
                        width: region.width,
                        height: region.height,
                        depth_or_array_layers: 1,
                    },
                );
            }
            return Ok(());
        }
        let mut shared = self.resources.0.borrow_mut();
        let Resources {
            device,
            presentation,
            ..
        } = &mut *shared;
        let pipeline = presentation.entry(target.format()).or_insert_with(|| {
            resources::pipeline(
                device,
                include_str!("shaders/present.wgsl"),
                target.format(),
                None,
                false,
            )
        });
        let mut bindings = self.presentation_bindings.borrow_mut();
        let binding = bindings.entry(target.format()).or_insert_with(|| {
            // Presentation consumes public sRGB-premultiplied bytes, not the
            // sRGB paint view, which decodes linear-premultiplied scene colors.
            let output_view = self.texture.create_view(&Default::default());
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("terminal presentation binding"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&output_view),
                }],
            })
        });
        let target_view = target.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal presentation"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &*binding, &[]);
        for region in regions {
            pass.set_scissor_rect(region.x, region.y, region.width, region.height);
            pass.draw(0..3, 0..1);
        }
        Ok(())
    }
}
