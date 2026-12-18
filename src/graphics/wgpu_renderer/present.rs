use super::resources::{Resources, validate_texture};
use super::*;
use wgpu::util::DeviceExt;

/// A destination viewport in physical pixels, measured from the target's top left.
///
/// Presentation clips this rectangle to the target. It never scales terminal cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentationRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PresentationRect {
    fn clipped(self, target: &wgpu::Texture) -> Option<Self> {
        let width = self.width.min(target.width().saturating_sub(self.x));
        let height = self.height.min(target.height().saturating_sub(self.y));
        (width != 0 && height != 0).then_some(Self {
            width,
            height,
            ..self
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum PresentationKind {
    Native,
    Positioned,
    Fill,
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct Parameters {
    origin: [u32; 4],
    color: [f32; 4],
}

pub(super) struct PresentationBinding {
    parameters: Option<Parameters>,
    binding: wgpu::BindGroup,
}

impl PresentationBinding {
    pub(super) fn allocation_bytes(&self) -> u64 {
        if self.parameters.is_some() {
            std::mem::size_of::<Parameters>() as u64
        } else {
            0
        }
    }
}

fn parameters(rect: PresentationRect, color: [u8; 4]) -> Parameters {
    let alpha = f32::from(color[3]) / 255.0;
    Parameters {
        origin: [rect.x, rect.y, 0, 0],
        color: [
            f32::from(color[0]) / 255.0 * alpha,
            f32::from(color[1]) / 255.0 * alpha,
            f32::from(color[2]) / 255.0 * alpha,
            alpha,
        ],
    }
}

fn validate_target(target: &wgpu::Texture, usage: wgpu::TextureUsages) -> Result<()> {
    validate_texture(target, target.width(), target.height(), usage)?;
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
    Ok(())
}

fn pipeline(
    shared: &mut Resources,
    format: wgpu::TextureFormat,
    kind: PresentationKind,
) -> &wgpu::RenderPipeline {
    let entry = match (kind, format.has_srgb_suffix()) {
        (PresentationKind::Native, false) => "fs_main",
        (PresentationKind::Native, true) => "fs_srgb",
        (PresentationKind::Positioned, false) => "fs_at",
        (PresentationKind::Positioned, true) => "fs_at_srgb",
        (PresentationKind::Fill, false) => "fs_fill",
        (PresentationKind::Fill, true) => "fs_fill_srgb",
    };
    shared
        .presentation
        .entry((format, kind))
        .or_insert_with(|| {
            resources::pipeline_entry(
                &shared.device,
                include_str!("shaders/present.wgsl"),
                format,
                None,
                false,
                entry,
            )
        })
}

pub(super) fn encode_fill(
    resources: &GpuResources,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::Texture,
    rect: PresentationRect,
    color: [u8; 4],
) -> Result<()> {
    if let Some(error) = resources.device_loss() {
        return Err(error);
    }
    validate_target(target, wgpu::TextureUsages::RENDER_ATTACHMENT)?;
    let Some(rect) = rect.clipped(target) else {
        return Ok(());
    };
    let mut shared = resources.0.borrow_mut();
    let buffer = shared
        .device
        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("terminal presentation fill"),
            contents: bytemuck::bytes_of(&parameters(rect, color)),
            usage: wgpu::BufferUsages::UNIFORM,
        });
    let device = shared.device.clone();
    let pipeline = pipeline(&mut shared, target.format(), PresentationKind::Fill);
    let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("terminal presentation fill binding"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 1,
            resource: buffer.as_entire_binding(),
        }],
    });
    draw(encoder, target, pipeline, &binding, [rect].into_iter());
    Ok(())
}

fn draw(
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::Texture,
    pipeline: &wgpu::RenderPipeline,
    binding: &wgpu::BindGroup,
    regions: impl Iterator<Item = PresentationRect>,
) {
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
    pass.set_bind_group(0, binding, &[]);
    for rect in regions {
        pass.set_scissor_rect(rect.x, rect.y, rect.width, rect.height);
        pass.draw(0..3, 0..1);
    }
}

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

    /// Present at native scale inside a host viewport, preserving pixels outside it.
    ///
    /// Larger sources are clipped. Smaller sources leave `fill` in the remaining
    /// viewport. Fill colors are straight-alpha sRGB bytes, written as premultiplied
    /// sRGB bytes, like the terminal output. The target requires RENDER_ATTACHMENT.
    /// Each call owns immutable placement data, so several calls can share an encoder.
    pub fn encode_present_at(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
        rect: PresentationRect,
        fill: [u8; 4],
    ) -> Result<()> {
        let _measurement = self.performance.start(performance::Stage::Presentation);
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        validate_target(target, wgpu::TextureUsages::RENDER_ATTACHMENT)?;
        self.validate_distinct_target(target)?;
        let Some(clipped) = rect.clipped(target) else {
            return Ok(());
        };
        self.performance.update(|stats| {
            stats.presentation_calls += 1;
            stats.presentation_regions += 1;
            stats.presentation_pixels += u64::from(clipped.width) * u64::from(clipped.height);
        });
        let mut shared = self.resources.0.borrow_mut();
        let device = shared.device.clone();
        let pipeline = pipeline(&mut shared, target.format(), PresentationKind::Positioned);
        let parameters = parameters(rect, fill);
        let mut bindings = self.presentation_bindings.borrow_mut();
        let key = (target.format(), PresentationKind::Positioned);
        if bindings
            .get(&key)
            .is_none_or(|cached| cached.parameters != Some(parameters))
        {
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("terminal presentation placement"),
                contents: bytemuck::bytes_of(&parameters),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let output_view = self.texture.create_view(&Default::default());
            let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("terminal positioned presentation binding"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&output_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: buffer.as_entire_binding(),
                    },
                ],
            });
            // Replacing this immutable binding leaves earlier encoded draws intact.
            bindings.insert(
                key,
                PresentationBinding {
                    parameters: Some(parameters),
                    binding,
                },
            );
        }
        draw(
            encoder,
            target,
            pipeline,
            &bindings[&key].binding,
            [clipped].into_iter(),
        );
        Ok(())
    }

    fn validate_distinct_target(&self, target: &wgpu::Texture) -> Result<()> {
        if target == &self.texture {
            return Err(invalid(
                "presentation target must differ from the terminal texture",
            ));
        }
        Ok(())
    }

    pub(super) fn validate_presentation_target(&self, target: &wgpu::Texture) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        let copy = target.format().remove_srgb_suffix() == FORMAT
            && target.usage().contains(wgpu::TextureUsages::COPY_DST);
        let usage = if copy {
            wgpu::TextureUsages::COPY_DST
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        };
        validate_texture(target, self.texture.width(), self.texture.height(), usage)?;
        validate_target(target, usage)?;
        self.validate_distinct_target(target)
    }

    pub(super) fn encode_present_regions(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
        regions: impl Iterator<Item = damage::DamageRect> + Clone,
    ) -> Result<()> {
        let _measurement = self.performance.start(performance::Stage::Presentation);
        self.validate_presentation_target(target)?;
        if regions.clone().next().is_none() {
            return Ok(());
        }
        self.performance.update(|stats| {
            stats.presentation_calls += 1;
            for region in regions.clone() {
                stats.presentation_regions += 1;
                stats.presentation_pixels += u64::from(region.width) * u64::from(region.height);
            }
        });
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
        let device = shared.device.clone();
        let pipeline = pipeline(&mut shared, target.format(), PresentationKind::Native);
        let mut bindings = self.presentation_bindings.borrow_mut();
        let cached = bindings
            .entry((target.format(), PresentationKind::Native))
            .or_insert_with(|| {
                // Read public sRGB-premultiplied bytes, not the linear paint view.
                let output_view = self.texture.create_view(&Default::default());
                let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("terminal presentation binding"),
                    layout: &pipeline.get_bind_group_layout(0),
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&output_view),
                    }],
                });
                PresentationBinding {
                    parameters: None,
                    binding,
                }
            });
        draw(
            encoder,
            target,
            pipeline,
            &cached.binding,
            regions.map(|region| PresentationRect {
                x: region.x,
                y: region.y,
                width: region.width,
                height: region.height,
            }),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{native_device, target};
    use super::*;

    #[test]
    fn positioned_pixels_clip_fill_and_preserve_srgb_bytes() -> Result<()> {
        let (device, queue) = native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let renderer = resources.renderer(RenderOptions {
            padding: 0,
            cell_width: 3,
            cell_height: 2,
            baseline: 1.0,
            show_cursor: false,
            ..Default::default()
        })?;
        // Include the sRGB transfer threshold and translucent premultiplied pixels.
        let source = [
            [10u8, 11, 12, 255],
            [128, 64, 32, 128],
            [255, 0, 128, 255],
            [0, 0, 0, 0],
            [1, 5, 9, 255],
            [20, 180, 70, 255],
        ];
        queue.write_texture(
            renderer.native_texture().as_image_copy(),
            bytemuck::cast_slice(&source),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(12),
                rows_per_image: Some(2),
            },
            renderer.native_texture().size(),
        );
        for format in [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ] {
            let target = target(
                &device,
                12,
                8,
                format,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            );
            let mut encoder = device.create_command_encoder(&Default::default());
            encode_fill(
                &resources,
                &mut encoder,
                &target,
                PresentationRect {
                    x: 0,
                    y: 0,
                    width: 12,
                    height: 8,
                },
                [34, 45, 56, 255],
            )?;
            encode_fill(
                &resources,
                &mut encoder,
                &target,
                PresentationRect {
                    x: 0,
                    y: 0,
                    width: 12,
                    height: 1,
                },
                [240, 30, 10, 255],
            )?;
            let viewports = [
                PresentationRect {
                    x: 1,
                    y: 2,
                    width: 5,
                    height: 3,
                },
                PresentationRect {
                    x: 8,
                    y: 5,
                    width: 2,
                    height: 1,
                },
                PresentationRect {
                    x: 11,
                    y: 7,
                    width: u32::MAX,
                    height: u32::MAX,
                },
            ];
            for rect in viewports {
                renderer.encode_present_at(&mut encoder, &target, rect, [80, 120, 200, 128])?;
            }
            // Empty and wholly off-target rectangles must leave every pixel intact.
            for rect in [
                PresentationRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 8,
                },
                PresentationRect {
                    x: u32::MAX,
                    y: 0,
                    width: u32::MAX,
                    height: 8,
                },
            ] {
                renderer.encode_present_at(&mut encoder, &target, rect, [255; 4])?;
            }
            queue.submit([encoder.finish()]);
            let pixels = Readback::new(&device, 12, 8)?.read(&device, &queue, &target)?;
            for y in 0..8u32 {
                for x in 0..12u32 {
                    let mut expected = if y == 0 {
                        [240, 30, 10, 255]
                    } else {
                        [34, 45, 56, 255]
                    };
                    for rect in viewports {
                        if x >= rect.x
                            && y >= rect.y
                            && x - rect.x < rect.width
                            && y - rect.y < rect.height
                        {
                            let local = (x - rect.x, y - rect.y);
                            expected = if local.0 < 3 && local.1 < 2 {
                                source[(local.1 * 3 + local.0) as usize]
                            } else {
                                [40, 60, 100, 128]
                            };
                        }
                    }
                    let pixel = &pixels[((y * 12 + x) * 4) as usize..][..4];
                    assert!(
                        pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1),
                        "{format:?} at ({x}, {y}): {pixel:?} != {expected:?}",
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn positioned_batch_fills_margins_and_rejects_invalid_targets() -> Result<()> {
        let (device, queue) = native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let mut renderer = resources.renderer(RenderOptions {
            padding: 0,
            cell_width: 4,
            cell_height: 4,
            baseline: 3.0,
            show_cursor: false,
            ..Default::default()
        })?;
        let mut session = crate::Session::replay(crate::SessionOptions {
            columns: 2,
            rows: 1,
            shell_integration: false,
            ..Default::default()
        })?;
        session.feed(b"\x1b[?25l\x1b[48;2;190;40;15m  ")?;
        let output = target(&device, 12, 8, FORMAT, TARGET_USAGE);
        let mut batch = GpuBatch::new(&resources)?;
        batch.clear(&output, [20, 30, 40, 255])?;
        batch.fill_rect(
            &output,
            PresentationRect {
                x: 2,
                y: 0,
                width: 8,
                height: 1,
            },
            [64, 217, 255, 255],
        )?;
        batch.render_at(
            &mut renderer,
            &mut session,
            &output,
            PresentationRect {
                x: 2,
                y: 2,
                width: 8,
                height: 4,
            },
            [0, 0, 0, 255],
        )?;
        batch.submit()?;
        let native =
            Readback::new(&device, 8, 4)?.read(&device, &queue, renderer.native_texture())?;
        let pixels = Readback::new(&device, 12, 8)?.read(&device, &queue, &output)?;
        for y in 0..8usize {
            for x in 0..12usize {
                let expected: &[u8] = if (2..10).contains(&x) && (2..6).contains(&y) {
                    &native[((y - 2) * 8 + x - 2) * 4..][..4]
                } else if (2..10).contains(&x) && y == 0 {
                    &[64, 217, 255, 255]
                } else {
                    &[20, 30, 40, 255]
                };
                assert_eq!(&pixels[(y * 12 + x) * 4..][..4], expected);
            }
        }
        let invalid = target(&device, 12, 8, FORMAT, wgpu::TextureUsages::COPY_SRC);
        let mut batch = GpuBatch::new(&resources)?;
        batch.clear(&output, [255; 4])?;
        assert_eq!(
            batch.clear(&invalid, [0; 4]).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert!(batch.submit().is_err());
        assert_eq!(
            Readback::new(&device, 12, 8)?.read(&device, &queue, &output)?,
            pixels
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        assert_eq!(
            renderer
                .encode_present_at(
                    &mut encoder,
                    renderer.native_texture(),
                    PresentationRect {
                        x: 0,
                        y: 0,
                        width: 8,
                        height: 4,
                    },
                    [0; 4]
                )
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput,
        );
        Ok(())
    }
}
